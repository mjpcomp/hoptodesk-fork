#[cfg(windows)]
use std::os::windows::prelude::*;
use std::{
    fmt::{Debug, Display},
    io::Cursor,
    path::{Path, PathBuf},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_derive::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufStream as TokioBufStream},
};

use crate::{anyhow::anyhow, bail, get_version_number, message_proto::*, ResultType, Stream};
// https://doc.rust-lang.org/std/os/windows/fs/trait.MetadataExt.html
use crate::{
    compress::{compress, decompress},
    config::Config,
};

static NEXT_JOB_ID: AtomicI32 = AtomicI32::new(1);

pub const BUNDLE_MIN_FILES: usize = 16;
pub const BUNDLE_MAX_BYTES: u64 = 100 * 1024 * 1024;
const READ_JOBS_BURST: Duration = Duration::from_millis(4);
const BUNDLE_PREFIX: &str = ".hoptodesk-bundle-";
const BUNDLE_SUFFIX: &str = ".tar.zst";

pub fn can_bundle_transfer(version: i64) -> bool {
    version >= get_version_number("1.46.2")
}

pub fn host_limits_write_backlog(version: i64) -> bool {
    version >= get_version_number("1.46.9")
}

fn bundle_name(id: i32) -> String {
    format!("{}{}-{}{}", BUNDLE_PREFIX, id, random_suffix(), BUNDLE_SUFFIX)
}

fn random_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub const MAX_RESUME_OFFSET: u64 = u32::MAX as u64;

pub fn check_resume_offset(offset: u64) -> ResultType<u32> {
    if offset > MAX_RESUME_OFFSET {
        bail!("resume offset {} is above the 4 GiB limit", offset);
    }
    Ok(offset as u32)
}

pub fn join_validated_path(base: &PathBuf, name: &str) -> ResultType<PathBuf> {
    let mut current = base.clone();
    let relative = Path::new(name);
    let components: Vec<_> = relative.components().collect();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        current.push(component);
        if let Ok(metadata) = std::fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() {
                bail!("{} is a symbolic link", current.display());
            }
        }
    }
    Ok(TransferJob::join(base, name))
}

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

async fn open_write_no_follow(path: &Path, truncate: bool) -> ResultType<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(truncate);
    #[cfg(unix)]
    {
        options.custom_flags(crate::libc::O_NOFOLLOW | crate::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).await?;
    if !file.metadata().await?.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    Ok(file)
}

async fn open_resume_staging(path: &Path, offset: u64) -> ResultType<File> {
    let file = open_write_no_follow(path, false).await?;
    let len = file.metadata().await?.len();
    if len != offset {
        bail!("staging file length {} does not match resume offset {}", len, offset);
    }
    Ok(file)
}

pub fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = create_private_file(path)?;
    std::io::Write::write_all(&mut file, contents).map_err(|e| {
        std::fs::remove_file(path).ok();
        e
    })
}

#[cfg(unix)]
pub fn replace_file(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "no folder or file name"));
    };
    let staged = dir.join(format!(".{}.{}", name.to_string_lossy(), std::process::id()));
    std::fs::remove_file(&staged).ok();
    let stored = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(crate::libc::O_NOFOLLOW)
        .open(&staged)
        .and_then(|mut file| std::io::Write::write_all(&mut file, contents).and_then(|_| file.sync_all()))
        .and_then(|_| std::fs::rename(&staged, path));
    if stored.is_err() {
        std::fs::remove_file(&staged).ok();
    }
    stored
}

#[cfg(target_os = "linux")]
fn owned_dir(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let euid = unsafe { crate::libc::geteuid() };
    std::fs::symlink_metadata(path)
        .map(|m| m.is_dir() && m.uid() == euid)
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn owned_private_dir(path: &Path) -> bool {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let _ = std::fs::DirBuilder::new().mode(0o700).create(path);
    owned_dir(path) && std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).is_ok()
}

pub fn private_temp_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let app = crate::config::APP_NAME.read().unwrap().to_lowercase();
        let in_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(&app));
        let cache = crate::config::Config::get_home().join(".cache");
        let _ = std::fs::create_dir_all(&cache);
        let in_home_cache = owned_dir(&cache).then(|| cache.join(&app));
        for dir in in_runtime_dir.into_iter().chain(in_home_cache) {
            if owned_private_dir(&dir) {
                return dir;
            }
        }
    }
    std::env::temp_dir()
}

pub fn write_private_temp_file(prefix: &str, ext: &str, contents: &[u8]) -> std::io::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("{}-{}.{}", prefix, random_suffix(), ext));
    write_private_file(&path, contents)?;
    Ok(path)
}

fn is_bundle_name(name: &str) -> bool {
    name.starts_with(BUNDLE_PREFIX) && name.ends_with(BUNDLE_SUFFIX)
}

#[derive(Debug, Default)]
struct BundleTemp {
    path: PathBuf,
}

impl Drop for BundleTemp {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            std::fs::remove_file(&self.path).ok();
        }
    }
}

fn build_bundle(id: i32, dir: &Path, files: &[FileEntry]) -> ResultType<(PathBuf, u64, String)> {
    let name = bundle_name(id);
    let archive_path = std::env::temp_dir().join(&name);
    let out = create_private_file(&archive_path)?;
    let encoder = zstd::stream::write::Encoder::new(out, 1)?.auto_finish();
    let mut builder = tar::Builder::new(encoder);
    builder.follow_symlinks(false);
    for entry in files {
        if entry.name.is_empty() {
            continue;
        }
        let tar_name = entry.name.replace('\\', "/");
        if entry.name.ends_with('/') {
            let tar_dir = tar_name.trim_end_matches('/');
            if !tar_dir.is_empty() {
                builder.append_dir(tar_dir, TransferJob::join(&dir.to_path_buf(), entry.name.trim_end_matches('/')))?;
            }
        } else {
            let full = TransferJob::join(&dir.to_path_buf(), &entry.name);
            builder.append_path_with_name(&full, &tar_name)?;
        }
    }
    builder.finish()?;
    drop(builder);
    let size = std::fs::metadata(&archive_path)?.len();
    Ok((archive_path, size, name))
}

pub fn extract_bundle(archive: &Path, dest: &Path) -> ResultType<usize> {
    let file = std::fs::File::open(archive)?;
    let decoder = zstd::stream::read::Decoder::new(file)?;
    let mut ar = tar::Archive::new(decoder);
    std::fs::create_dir_all(dest)?;
    let dest = dest.canonicalize().unwrap_or_else(|_| dest.to_path_buf());
    let mut count = 0;
    for entry in ar.entries()? {
        let mut entry = entry?;
        let rel = entry.path()?.into_owned();
        if rel.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_))) {
            bail!("unsafe path in bundle: {:?}", rel);
        }
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            log::warn!("skipping {:?} entry in bundle: {:?}", kind, rel);
            continue;
        }
        if !entry.unpack_in(&dest)? {
            bail!("path escapes destination: {:?}", rel);
        }
        count += 1;
    }
    Ok(count)
}

pub fn sweep_stale_bundles() {
    let dir = std::env::temp_dir();
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(60 * 60))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !is_bundle_name(&name) {
                continue;
            }
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|m| m < cutoff)
                .unwrap_or(true);
            if stale {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }
}

pub fn get_next_job_id() -> i32 {
    NEXT_JOB_ID.fetch_add(1, Ordering::SeqCst)
}

pub fn update_next_job_id(id: i32) {
    NEXT_JOB_ID.store(id, Ordering::SeqCst);
}

fn expand_home(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => Config::get_home(),
        Ok(rest) => Config::get_home().join(rest),
        Err(_) => path.to_path_buf(),
    }
}

pub fn read_dir(path: &Path, include_hidden: bool) -> ResultType<FileDirectory> {
    let path = &expand_home(path);
    let mut dir = FileDirectory {
        path: get_string(path),
        ..Default::default()
    };
    #[cfg(windows)]
    if "/" == &get_string(path) {
        let drives = unsafe { winapi::um::fileapi::GetLogicalDrives() };
        for i in 0..32 {
            if drives & (1 << i) != 0 {
                let name = format!(
                    "{}:",
                    std::char::from_u32('A' as u32 + i as u32).unwrap_or('A')
                );
                dir.entries.push(FileEntry {
                    name,
                    entry_type: FileType::DirDrive.into(),
                    ..Default::default()
                });
            }
        }
        return Ok(dir);
    }
    for entry in path.read_dir()?.flatten() {
        let p = entry.path();
        let name = p
            .file_name()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let mut is_hidden = false;
        let meta;
        if let Ok(tmp) = entry.metadata() {
            meta = tmp;
        } else {
            continue;
        }
        // docs.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants
        #[cfg(windows)]
        if meta.file_attributes() & 0x2 != 0 {
            is_hidden = true;
        }
        #[cfg(not(windows))]
        if name.find('.').unwrap_or(usize::MAX) == 0 {
            is_hidden = true;
        }
        if is_hidden && !include_hidden {
            continue;
        }
        let is_link = meta.file_type().is_symlink();
        let is_dir = if is_link { p.is_dir() } else { meta.is_dir() };
        let (entry_type, size) = {
            if is_dir {
                if is_link {
                    (FileType::DirLink.into(), 0)
                } else {
                    (FileType::Dir.into(), 0)
                }
            } else if is_link {
                (FileType::FileLink.into(), 0)
            } else {
                (FileType::File.into(), meta.len())
            }
        };
        let modified_time = meta
            .modified()
            .map(|x| {
                x.duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .map(|x| x.as_secs())
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        dir.entries.push(FileEntry {
            name: get_file_name(&p),
            entry_type,
            is_hidden,
            size,
            modified_time,
            ..Default::default()
        });
    }
    Ok(dir)
}

#[inline]
pub fn get_file_name(p: &Path) -> String {
    p.file_name()
        .map(|p| p.to_str().unwrap_or(""))
        .unwrap_or("")
        .to_owned()
}

#[inline]
pub fn get_string(path: &Path) -> String {
    path.to_str().unwrap_or("").to_owned()
}

#[inline]
pub fn get_path(path: &str) -> PathBuf {
    Path::new(path).to_path_buf()
}

#[inline]
pub fn get_home_as_string() -> String {
    get_string(&Config::get_home())
}

fn read_dir_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
) -> ResultType<Vec<FileEntry>> {
    let mut files = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = read_dir(path, include_hidden)?;
        for entry in fd.entries.iter() {
            match entry.entry_type.enum_value() {
                Ok(FileType::File) => {
                    let mut entry = entry.clone();
                    entry.name = get_string(&prefix.join(entry.name));
                    files.push(entry);
                }
                Ok(FileType::Dir) => {
                    if let Ok(mut tmp) = read_dir_recursive(
                        &path.join(&entry.name),
                        &prefix.join(&entry.name),
                        include_hidden,
                    ) {
                        if tmp.is_empty() {
                            // Empty directory — add marker so it gets created on remote
                            let mut dir_entry = FileEntry::new();
                            dir_entry.name = get_string(&prefix.join(&entry.name)) + "/";
                            dir_entry.entry_type = FileType::Dir.into();
                            dir_entry.size = 0;
                            files.push(dir_entry);
                        } else {
                            for entry in tmp.drain(0..) {
                                files.push(entry);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(files)
    } else if path.is_file() {
        let (size, modified_time) = if let Ok(meta) = std::fs::metadata(path) {
            (
                meta.len(),
                meta.modified()
                    .map(|x| {
                        x.duration_since(std::time::SystemTime::UNIX_EPOCH)
                            .map(|x| x.as_secs())
                            .unwrap_or(0)
                    })
                    .unwrap_or(0),
            )
        } else {
            (0, 0)
        };
        files.push(FileEntry {
            entry_type: FileType::File.into(),
            size,
            modified_time,
            ..Default::default()
        });
        Ok(files)
    } else {
        bail!("Not exists");
    }
}

pub fn get_recursive_files(path: &str, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    read_dir_recursive(&get_path(path), &get_path(""), include_hidden)
}

pub const SEARCH_MAX_RESULTS: usize = 500;
pub const SEARCH_MAX_DEPTH: usize = 32;
pub const SEARCH_BUDGET_SECS: u64 = 15;

pub fn search_dir_recursive(
    path: &str,
    pattern: &str,
    include_hidden: bool,
) -> ResultType<(Vec<FileEntry>, bool)> {
    let needle = pattern.to_lowercase();
    if needle.is_empty() {
        bail!("Empty pattern");
    }
    let root = get_path(path);
    if !root.is_dir() {
        bail!("Not a directory");
    }
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(SEARCH_BUDGET_SECS);
    let mut results = Vec::new();
    let mut truncated = false;
    let mut queue: std::collections::VecDeque<(PathBuf, PathBuf, usize)> = Default::default();
    queue.push_back((root, get_path(""), 0));
    let mut visited_dirs = 0usize;
    'outer: while let Some((dir, prefix, depth)) = queue.pop_front() {
        if std::time::Instant::now() >= deadline {
            truncated = true;
            break;
        }
        visited_dirs += 1;
        if visited_dirs % 64 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let fd = match read_dir(&dir, include_hidden) {
            Ok(fd) => fd,
            Err(_) => continue,
        };
        for entry in fd.entries.iter() {
            if entry.name.to_lowercase().contains(&needle) {
                let mut hit = entry.clone();
                hit.name = get_string(&prefix.join(&entry.name));
                results.push(hit);
                if results.len() >= SEARCH_MAX_RESULTS {
                    truncated = true;
                    break 'outer;
                }
            }
            if entry.entry_type.enum_value() == Ok(FileType::Dir) && depth < SEARCH_MAX_DEPTH {
                queue.push_back((dir.join(&entry.name), prefix.join(&entry.name), depth + 1));
            }
        }
    }
    Ok((results, truncated))
}

fn read_empty_dirs_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    let mut dirs = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = read_dir(path, include_hidden)?;
        if fd.entries.is_empty() {
            dirs.push(fd);
        } else {
            for entry in fd.entries.iter() {
                match entry.entry_type.enum_value() {
                    Ok(FileType::Dir) => {
                        if let Ok(mut tmp) = read_empty_dirs_recursive(
                            &path.join(&entry.name),
                            &prefix.join(&entry.name),
                            include_hidden,
                        ) {
                            for entry in tmp.drain(0..) {
                                dirs.push(entry);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(dirs)
    } else if path.is_file() {
        Ok(dirs)
    } else {
        bail!("Not exists");
    }
}

pub fn get_empty_dirs_recursive(
    path: &str,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    read_empty_dirs_recursive(&get_path(path), &get_path(""), include_hidden)
}

#[inline]
pub fn is_file_exists(file_path: &str) -> bool {
    return Path::new(file_path).exists();
}

#[inline]
pub fn can_enable_overwrite_detection(version: i64) -> bool {
    version >= get_version_number("1.40.4")
}

#[repr(i32)]
#[derive(Copy, Clone, Serialize, Debug, PartialEq)]
pub enum JobType {
    Generic = 0,
    Printer = 1,
}

impl Default for JobType {
    fn default() -> Self {
        JobType::Generic
    }
}

impl From<JobType> for file_transfer_send_request::FileType {
    fn from(t: JobType) -> Self {
        match t {
            JobType::Generic => file_transfer_send_request::FileType::Generic,
            JobType::Printer => file_transfer_send_request::FileType::Printer,
        }
    }
}

impl From<i32> for JobType {
    fn from(value: i32) -> Self {
        match value {
            0 => JobType::Generic,
            1 => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

impl Into<i32> for JobType {
    fn into(self) -> i32 {
        self as i32
    }
}

impl JobType {
    pub fn from_proto(t: ::protobuf::EnumOrUnknown<file_transfer_send_request::FileType>) -> Self {
        match t.enum_value() {
            Ok(file_transfer_send_request::FileType::Generic) => JobType::Generic,
            Ok(file_transfer_send_request::FileType::Printer) => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

#[derive(Debug)]
pub enum DataSource {
    FilePath(PathBuf),
    MemoryCursor(Cursor<Vec<u8>>),
}

impl Default for DataSource {
    fn default() -> Self {
        DataSource::FilePath(PathBuf::new())
    }
}

impl serde::Serialize for DataSource {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            DataSource::FilePath(p) => serializer.serialize_str(p.to_str().unwrap_or("")),
            DataSource::MemoryCursor(_) => serializer.serialize_str(""),
        }
    }
}

impl Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataSource::FilePath(p) => write!(f, "File: {}", p.to_string_lossy().to_string()),
            DataSource::MemoryCursor(_) => write!(f, "Bytes"),
        }
    }
}

impl DataSource {
    fn to_meta(&self) -> String {
        match self {
            DataSource::FilePath(p) => p.to_string_lossy().to_string(),
            DataSource::MemoryCursor(_) => "".to_string(),
        }
    }
}

enum DataStream {
    FileStream(File),
    BufStream(TokioBufStream<Cursor<Vec<u8>>>),
}

impl Debug for DataStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataStream::FileStream(fs) => write!(f, "{:?}", fs),
            DataStream::BufStream(_) => write!(f, "BufStream"),
        }
    }
}

impl DataStream {
    async fn write_all(&mut self, buf: &[u8]) -> ResultType<()> {
        match self {
            DataStream::FileStream(fs) => fs.write_all(buf).await?,
            DataStream::BufStream(bs) => bs.write_all(buf).await?,
        }
        Ok(())
    }

    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DataStream::FileStream(fs) => fs.read(buf).await,
            DataStream::BufStream(bs) => bs.read(buf).await,
        }
    }
}

#[derive(Default, Serialize, Deserialize, Debug)]
pub struct FileDigest {
    pub size: u64,
    pub modified: u64,
}

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    pub id: i32,
    pub r#type: JobType,
    pub remote: String,
    pub data_source: DataSource,
    pub show_hidden: bool,
    pub is_remote: bool,
    pub is_last_job: bool,
    pub is_resume: bool,
    pub file_num: i32,
    #[serde(skip_serializing)]
    pub files: Vec<FileEntry>,
    pub conn_id: i32, // server only

    #[serde(skip_serializing)]
    data_stream: Option<DataStream>,
    pub total_size: u64,
    finished_size: u64,
    transferred: u64,
    enable_overwrite_detection: bool,
    file_confirmed: bool,
    // indicating the last file is skipped
    file_skipped: bool,
    file_is_waiting: bool,
    default_overwrite_strategy: Option<bool>,
    #[serde(skip_serializing)]
    digest: FileDigest,
    #[serde(skip_serializing)]
    pub direct: bool,
    #[serde(skip_serializing)]
    file_error: Option<String>,
    #[serde(skip_serializing)]
    #[allow(dead_code)]
    bundle_temp: Option<BundleTemp>,
    #[serde(skip_serializing)]
    is_bundle: bool,
    #[serde(skip_serializing)]
    require_overwrite_confirm: bool,
    #[serde(skip_serializing)]
    overwrite_confirmed_file: Option<i32>,
    #[serde(skip_serializing)]
    pending_resume_offset: Option<(i32, u32)>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct TransferJobMeta {
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default)]
    pub file_num: i32,
    #[serde(default)]
    pub is_remote: bool,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct RemoveJobMeta {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub no_confirm: bool,
}

#[inline]
fn get_ext(name: &str) -> &str {
    if let Some(i) = name.rfind('.') {
        return &name[i + 1..];
    }
    ""
}

#[inline]
fn is_compressed_file(name: &str) -> bool {
    let compressed_exts = ["xz", "gz", "zip", "7z", "rar", "bz2", "tgz", "png", "jpg"];
    let ext = get_ext(name);
    compressed_exts.iter().any(|x| ext.eq_ignore_ascii_case(x))
}

fn validate_file_name_no_traversal(name: &str) -> ResultType<()> {
    if name.bytes().any(|b| b == 0) {
        bail!("file name contains null bytes");
    }
    if name
        .split(|c: char| c == '/' || (cfg!(windows) && c == '\\'))
        .any(|s| s == "..")
    {
        bail!("path traversal detected in file name");
    }
    #[cfg(windows)]
    {
        let bytes = name.as_bytes();
        if (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
            || name.starts_with('\\')
        {
            bail!("absolute path detected in file name");
        }
    }
    if name.starts_with('/') {
        bail!("absolute path detected in file name");
    }
    Ok(())
}

fn is_drive_entry(entry: &FileEntry) -> bool {
    let name = entry.name.as_bytes();
    entry.entry_type.enum_value() == Ok(FileType::DirDrive)
        && name.len() == 2
        && name[0].is_ascii_alphabetic()
        && name[1] == b':'
}

pub fn drop_unsafe_entries(entries: &mut Vec<FileEntry>) {
    entries.retain(|e| {
        !e.name.is_empty()
            && (is_drive_entry(e)
                || match validate_file_name_no_traversal(&e.name) {
                    Ok(()) => true,
                    Err(err) => {
                        log::warn!("Dropping listing entry {:?}: {}", e.name, err);
                        false
                    }
                })
    });
}

fn validate_transfer_file_names(files: &[FileEntry]) -> ResultType<()> {
    if files.len() == 1 && files[0].name.is_empty() {
        return Ok(());
    }
    for file in files {
        if file.name.is_empty() {
            bail!("empty file name in multi-file transfer");
        }
        validate_file_name_no_traversal(&file.name)?;
    }
    Ok(())
}

impl TransferJob {
    #[allow(clippy::too_many_arguments)]
    pub fn new_write(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        files: Vec<FileEntry>,
        enable_overwrite_detection: bool,
    ) -> Self {
        log::info!("new write {}", data_source);
        let total_size = files.iter().map(|x| x.size).sum();
        Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files,
            total_size,
            enable_overwrite_detection,
            ..Default::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_read(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
        allow_bundle: bool,
    ) -> ResultType<Self> {
        log::info!("new read {}", data_source);
        let (mut files, mut total_size) = match &data_source {
            DataSource::FilePath(p) => {
                let p = p.to_str().ok_or(anyhow!("Invalid path"))?;
                let files = get_recursive_files(p, show_hidden)?;
                let total_size = files.iter().map(|x| x.size).sum();
                (files, total_size)
            }
            DataSource::MemoryCursor(c) => (Vec::new(), c.get_ref().len() as u64),
        };
        let mut data_source = data_source;
        let mut bundle_temp = None;
        if allow_bundle && r#type == JobType::Generic && file_num == 0 {
            if let DataSource::FilePath(p) = &data_source {
                let regular = files.iter().filter(|f| !f.name.ends_with('/')).count();
                if p.is_dir()
                    && regular >= BUNDLE_MIN_FILES
                    && total_size > 0
                    && total_size <= BUNDLE_MAX_BYTES
                {
                    match build_bundle(id, p, &files) {
                        Ok((archive_path, archive_size, name)) => {
                            log::info!(
                                "bundling {} files ({} bytes) into {}",
                                regular,
                                total_size,
                                name
                            );
                            files = vec![FileEntry {
                                name,
                                entry_type: FileType::File.into(),
                                size: archive_size,
                                modified_time: SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|x| x.as_secs())
                                    .unwrap_or(0),
                                ..Default::default()
                            }];
                            total_size = archive_size;
                            data_source =
                                DataSource::FilePath(archive_path.parent().map(|x| x.to_path_buf()).unwrap_or_default());
                            bundle_temp = Some(BundleTemp { path: archive_path });
                        }
                        Err(err) => {
                            log::warn!("bundle build failed, sending per-file: {}", err);
                        }
                    }
                }
            }
        }
        Ok(Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files,
            total_size,
            enable_overwrite_detection,
            is_bundle: bundle_temp.is_some(),
            bundle_temp,
            ..Default::default()
        })
    }

    pub async fn get_buf_data(self) -> ResultType<Option<Vec<u8>>> {
        match self.data_stream {
            Some(DataStream::BufStream(mut bs)) => {
                bs.flush().await?;
                Ok(Some(bs.into_inner().into_inner()))
            }
            _ => Ok(None),
        }
    }

    #[inline]
    pub fn files(&self) -> &Vec<FileEntry> {
        &self.files
    }

    #[inline]
    pub fn is_bundle(&self) -> bool {
        self.is_bundle
    }

    #[inline]
    pub fn set_bundle(&mut self, v: bool) {
        self.is_bundle =
            v && self.files.len() == 1 && is_bundle_name(&self.files[0].name);
    }

    #[inline]
    pub fn set_require_overwrite_confirm(&mut self, v: bool) {
        self.require_overwrite_confirm = v;
    }

    pub fn bundle_archive_and_dest(&self) -> Option<(PathBuf, PathBuf)> {
        if !self.is_bundle {
            return None;
        }
        if let DataSource::FilePath(dest) = &self.data_source {
            let name = self.files.first().map(|f| f.name.clone())?;
            Some((Self::join(dest, &name), dest.clone()))
        } else {
            None
        }
    }

    #[inline]
    pub fn set_files(&mut self, files: Vec<FileEntry>) -> ResultType<()> {
        if !self.files.is_empty() {
            bail!("The file list was already set");
        }
        validate_transfer_file_names(&files)?;
        // Create empty directories upfront (Dir marker entries have trailing "/")
        if let DataSource::FilePath(p) = &self.data_source {
            for f in &files {
                if f.name.ends_with('/') {
                    let dir_path = Self::join(p, &f.name);
                    std::fs::create_dir_all(&dir_path).ok();
                }
            }
        }
        self.files = files;
        Ok(())
    }

    #[inline]
    pub fn set_digest(&mut self, size: u64, modified: u64) {
        self.digest.size = size;
        self.digest.modified = modified;
    }

    #[inline]
    pub fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    #[inline]
    pub fn finished_size(&self) -> u64 {
        self.finished_size
    }

    #[inline]
    pub fn transferred(&self) -> u64 {
        self.transferred
    }

    #[inline]
    pub fn file_num(&self) -> i32 {
        self.file_num
    }

    pub fn modify_time(&self) {
        if self.r#type == JobType::Printer {
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let file_num = self.file_num as usize;
            if file_num < self.files.len() {
                let entry = &self.files[file_num];
                let path = Self::join(p, &entry.name);
                let download_path = format!("{}.download", get_string(&path));
                let digest_path = format!("{}.digest", get_string(&path));
                std::fs::remove_file(digest_path).ok();
                std::fs::rename(download_path, &path).ok();
                filetime::set_file_mtime(
                    &path,
                    filetime::FileTime::from_unix_time(entry.modified_time as _, 0),
                )
                .ok();
            }
        }
    }

    pub fn remove_download_file(&self) {
        if self.r#type == JobType::Printer {
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let file_num = self.file_num as usize;
            if file_num < self.files.len() {
                let entry = &self.files[file_num];
                let path = Self::join(p, &entry.name);
                let download_path = format!("{}.download", get_string(&path));
                let digest_path = format!("{}.digest", get_string(&path));
                std::fs::remove_file(download_path).ok();
                std::fs::remove_file(digest_path).ok();
                if self.is_bundle {
                    std::fs::remove_file(&path).ok();
                }
            }
        }
    }

    #[inline]
    pub fn set_finished_size_on_resume(&mut self) {
        if self.is_resume && self.file_num > 0 {
            let finished_size: u64 = self
                .files
                .iter()
                .take(self.file_num as usize)
                .map(|file| file.size)
                .sum();
            self.finished_size = finished_size;
        }
    }

    pub async fn write(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if block.id != self.id {
            bail!("Wrong id");
        }
        match &self.data_source {
            DataSource::FilePath(p) => {
                let file_num = block.file_num as usize;
                if file_num >= self.files.len() {
                    bail!("Wrong file number");
                }
                // Empty directory marker — create dir and skip file handling
                if self.files[file_num].name.ends_with('/') {
                    let dir_path = join_validated_path(p, &self.files[file_num].name)?;
                    if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                        file.sync_all().await?;
                    }
                    if self.data_stream.take().is_some() {
                        self.modify_time();
                    }
                    std::fs::create_dir_all(&dir_path).ok();
                    self.file_num = block.file_num;
                    return Ok(());
                }
                if file_num != self.file_num as usize || self.data_stream.is_none() {
                    if let Some((num, offset)) = self.pending_resume_offset {
                        if num == block.file_num {
                            bail!(
                                "confirmed resume offset {} was not applied, refusing to overwrite the staging file",
                                offset
                            );
                        }
                    }
                    self.modify_time();
                    if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                        file.sync_all().await?;
                    }
                    if self.require_overwrite_confirm
                        && self.r#type == JobType::Generic
                        && self.overwrite_confirmed_file != Some(block.file_num)
                    {
                        let target = Self::join(p, &self.files[file_num].name);
                        if std::fs::symlink_metadata(&target).is_ok() {
                            bail!("Overwrite of {} was not confirmed", get_string(&target));
                        }
                    }
                    self.file_num = block.file_num;
                    self.pending_resume_offset = None;
                    let entry = &self.files[file_num];
                    let (path, digest_path) = if self.r#type == JobType::Printer {
                        (p.to_string_lossy().to_string(), None)
                    } else {
                        let path = join_validated_path(p, &entry.name)?;
                        if let Some(pp) = path.parent() {
                            std::fs::create_dir_all(pp).ok();
                        }
                        let file_path = get_string(&path);
                        (
                            format!("{}.download", &file_path),
                            Some(format!("{}.digest", &file_path)),
                        )
                    };
                    if let Some(dp) = digest_path.as_ref() {
                        if std::fs::symlink_metadata(dp).is_ok() {
                            std::fs::remove_file(dp)?;
                        }
                    }
                    self.data_stream = Some(DataStream::FileStream(
                        open_write_no_follow(Path::new(&path), true).await?,
                    ));
                    if let Some(dp) = digest_path.as_ref() {
                        if let Ok(mut digest_file) = open_write_no_follow(Path::new(dp), true).await {
                            digest_file
                                .write_all(json!(self.digest).to_string().as_bytes())
                                .await
                                .ok();
                        }
                    }
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(c.clone())));
                }
            }
        }
        if block.compressed {
            let tmp = decompress(&block.data);
            self.data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .write_all(&tmp)
                .await?;
            self.finished_size += tmp.len() as u64;
        } else {
            self.data_stream
                .as_mut()
                .ok_or(anyhow!("file is None"))?
                .write_all(&block.data)
                .await?;
            self.finished_size += block.data.len() as u64;
        }
        self.transferred += block.data.len() as u64;
        
        // Flush/sync written data periodically to prevent OS buffer accumulation
        // but avoid doing it on every single block as that kills small-file throughput.
        if let DataSource::FilePath(_) = &self.data_source {
            let file_num = block.file_num as usize;
            if file_num < self.files.len() {
                let entry = &self.files[file_num];
                if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                    let file_complete = self.finished_size >= entry.size;
                    // Flush on file completion or periodically; use larger interval on direct connections
                    let flush_interval: u64 = if self.direct { 2 * 1024 * 1024 } else { 512 * 1024 };
                    if file_complete || self.transferred % flush_interval < block.data.len() as u64 {
                        file.flush().await?;
                    }
                }
            }
        }
        
        Ok(())
    }

    #[inline]
    pub fn join(p: &PathBuf, name: &str) -> PathBuf {
        if name.is_empty() {
            p.clone()
        } else {
            p.join(name)
        }
    }

    pub async fn read(&mut self, stream: &mut Stream) -> ResultType<Option<FileTransferBlock>> {
        let file_num = self.file_num as usize;
        let name: &str;
        match &mut self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    self.data_stream.take();
                    return Ok(None);
                };
                name = &self.files[file_num].name;
                // Skip empty directory markers — no data to send
                if name.ends_with('/') {
                    self.file_num += 1;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                    return Ok(Some(FileTransferBlock {
                        id: self.id,
                        file_num: file_num as _,
                        data: bytes::Bytes::new(),
                        ..Default::default()
                    }));
                }
                if self.data_stream.is_none() {
                    match File::open(Self::join(p, name)).await {
                        Ok(file) => {
                            self.data_stream = Some(DataStream::FileStream(file));
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            self.file_num += 1;
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                            self.file_error = Some(msg);
                            return Err(err.into());
                        }
                    }
                }
            }
            DataSource::MemoryCursor(c) => {
                name = "";
                if self.data_stream.is_none() {
                    let mut t = std::io::Cursor::new(Vec::new());
                    std::mem::swap(&mut t, c);
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(t)));
                }
            }
        }
        if self.r#type == JobType::Generic {
            if self.enable_overwrite_detection && !self.file_confirmed() {
                if !self.file_is_waiting() {
                    self.send_current_digest(stream).await?;
                    self.set_file_is_waiting(true);
                }
                return Ok(None);
            }
        }
        
        let buf_size: usize = if self.direct { 128 * 1024 } else { 64 * 1024 };
        let mut buf: Vec<u8> = vec![0; buf_size];
        let mut compressed = false;
        let mut offset: usize = 0;
        
        loop {
            match self
                .data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .read(&mut buf[offset..])
                .await
            {
                Err(err) => {
                    let msg = err.to_string();
                    self.file_num += 1;
                    self.data_stream = None;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                    self.file_error = Some(msg);
                    return Err(err.into());
                }
                Ok(n) => {
                    offset += n;
                    if n == 0 || offset == buf_size {
                        break;
                    }
                }
            }
        }
        
        // Resize buffer to actual data size to save memory
        unsafe { buf.set_len(offset) };
        
        if offset == 0 {
            if matches!(self.data_source, DataSource::MemoryCursor(_)) {
                self.data_stream.take();
                return Ok(None);
            }
            self.file_num += 1;
            self.data_stream = None;
            self.file_confirmed = false;
            self.file_is_waiting = false;
        } else {
            self.finished_size += offset as u64;
            // More conservative compression - only for larger blocks and with stricter savings requirement
            if matches!(self.data_source, DataSource::FilePath(_)) 
                && !is_compressed_file(name) 
                && offset > 16384 { // Only compress blocks larger than 16KB
                let tmp = compress(&buf);
                // Only use compression if it saves at least 20% to justify CPU cost
                if !tmp.is_empty() && tmp.len() + (tmp.len() / 5) < buf.len() {
                    buf = tmp;
                    compressed = true;
                }
            }
            self.transferred += buf.len() as u64;
        }
        
        Ok(Some(FileTransferBlock {
            id: self.id,
            file_num: file_num as _,
            data: buf.into(),
            compressed,
            ..Default::default()
        }))
    }

    // Only for generic job and file stream
    async fn send_current_digest(&mut self, stream: &mut Stream) -> ResultType<()> {
        let mut msg = Message::new();
        let mut resp = FileResponse::new();
        let meta = match self.data_stream.as_ref().ok_or(anyhow!("file is None"))? {
            DataStream::FileStream(file) => file.metadata().await?,
            DataStream::BufStream(_) => bail!("No need to send digest for buf stream"),
        };
        let last_modified = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs();
        resp.set_digest(FileTransferDigest {
            id: self.id,
            file_num: self.file_num,
            last_modified,
            file_size: meta.len(),
            is_resume: self.is_resume,
            ..Default::default()
        });
        msg.set_file_response(resp);
        stream.send(&msg).await?;
        log::debug!(
            "id: {}, file_num: {}, digest message is sent. waiting for confirm. msg: {:?}",
            self.id,
            self.file_num,
            msg
        );
        Ok(())
    }

    pub fn set_overwrite_strategy(&mut self, overwrite_strategy: Option<bool>) {
        self.default_overwrite_strategy = overwrite_strategy;
    }

    pub fn default_overwrite_strategy(&self) -> Option<bool> {
        self.default_overwrite_strategy
    }

    pub fn set_file_confirmed(&mut self, file_confirmed: bool) {
        log::debug!("id: {}, file_confirmed: {}", self.id, file_confirmed);
        self.file_confirmed = file_confirmed;
        self.file_skipped = false;
    }

    pub fn set_file_is_waiting(&mut self, file_is_waiting: bool) {
        self.file_is_waiting = file_is_waiting;
    }

    #[inline]
    pub fn file_is_waiting(&self) -> bool {
        self.file_is_waiting
    }

    #[inline]
    pub fn file_confirmed(&self) -> bool {
        self.file_confirmed
    }

    /// Indicating whether the last file is skipped
    #[inline]
    pub fn file_skipped(&self) -> bool {
        self.file_skipped
    }

    /// Indicating whether the whole task is skipped
    #[inline]
    pub fn job_skipped(&self) -> bool {
        self.file_skipped() && self.files.len() == 1
    }

    /// Check whether the job is completed after `read` returns `None`
    /// This is a helper function which gives additional lifecycle when the job reads `None`.
    /// If returns `true`, it means we can delete the job automatically. `False` otherwise.
    ///
    /// [`Note`]
    /// Conditions:
    /// 1. Files are not waiting for confirmation by peers.
    #[inline]
    pub fn job_completed(&self) -> bool {
        // has no error, Condition 2
        !self.enable_overwrite_detection || (!self.file_confirmed && !self.file_is_waiting)
    }

    /// Get job error message, useful for getting status when job had finished
    pub fn job_error(&self) -> Option<String> {
        if self.job_skipped() {
            return Some("skipped".to_string());
        }
        self.file_error.clone()
    }

    pub fn set_file_skipped(&mut self) -> bool {
        log::debug!("skip file {} in job {}", self.file_num, self.id);
        self.data_stream.take();
        self.set_file_confirmed(false);
        self.set_file_is_waiting(false);
        self.file_num += 1;
        self.file_skipped = true;
        true
    }

    async fn set_stream_offset(&mut self, file_num: usize, offset: u64) {
        if file_num >= self.files.len() {
            return;
        }
        if let DataSource::FilePath(p) = &self.data_source {
            let entry = &self.files[file_num];
            let path = Self::join(p, &entry.name);
            let file_path = get_string(&path);
            let download_path = format!("{}.download", &file_path);
            let digest_path = format!("{}.digest", &file_path);

            let mut f = if Path::new(&download_path).exists() && Path::new(&digest_path).exists() {
                if let Err(e) = join_validated_path(p, &entry.name) {
                    log::warn!("Failed to resume file {}: {}", download_path, e);
                    return;
                }
                match open_resume_staging(Path::new(&download_path), offset).await {
                    Ok(f) => f,
                    Err(e) => {
                        log::warn!("Failed to resume file {}: {}", download_path, e);
                        return;
                    }
                }
            } else if Path::new(&file_path).exists() {
                // If `file_path` exists, seek (reader) to the offset
                match File::open(&file_path).await {
                    Ok(f) => f,
                    Err(e) => {
                        log::warn!("Failed to open file {}: {}", file_path, e);
                        return;
                    }
                }
            } else {
                log::warn!(
                    "File {} not found, cannot seek to offset {}",
                    file_path,
                    offset
                );
                return;
            };
            if f.seek(std::io::SeekFrom::Start(offset)).await.is_ok() {
                self.data_stream = Some(DataStream::FileStream(f));
                self.transferred += offset;
                self.finished_size += offset;
                self.pending_resume_offset = None;
            }
        }
    }

    pub async fn confirm(&mut self, r: &FileTransferSendConfirmRequest) -> bool {
        if let Some(file_transfer_send_confirm_request::Union::OffsetBlk(_)) = r.union {
            self.overwrite_confirmed_file = Some(r.file_num);
        }
        if self.file_num() != r.file_num {
            //log::info!("file num truncated, ignoring");
        } else {
            match r.union {
                Some(file_transfer_send_confirm_request::Union::Skip(s)) => {
                    if s {
                        self.set_file_skipped();
                    } else {
                        self.set_file_confirmed(true);
                    }
                }
                Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) => {
                    self.set_file_confirmed(true);
                    // If offset is greater than 0, we need to seek to the offset
                    if offset > 0 {
                        self.pending_resume_offset = Some((r.file_num, offset));
                        self.set_stream_offset(r.file_num as usize, offset as u64)
                            .await;
                    }
                }
                _ => {}
            }
        }
        true
    }

    #[inline]
    pub fn gen_meta(&self) -> TransferJobMeta {
        TransferJobMeta {
            id: self.id,
            remote: self.remote.to_string(),
            to: self.data_source.to_meta(),
            file_num: self.file_num,
            show_hidden: self.show_hidden,
            is_remote: self.is_remote,
        }
    }
}

#[inline]
pub fn new_error<T: std::string::ToString>(id: i32, err: T, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_error(FileTransferError {
        id,
        error: err.to_string(),
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_dir(id: i32, path: String, files: Vec<FileEntry>) -> Message {
    new_dir2(id, path, files, false)
}

pub fn new_dir2(id: i32, path: String, files: Vec<FileEntry>, is_bundle: bool) -> Message {
    let mut resp = FileResponse::new();
    resp.set_dir(FileDirectory {
        id,
        path,
        entries: files,
        is_bundle,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_block(block: FileTransferBlock) -> Message {
    let mut resp = FileResponse::new();
    resp.set_block(block);
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_send_confirm(r: FileTransferSendConfirmRequest) -> Message {
    let mut msg_out = Message::new();
    let mut action = FileAction::new();
    action.set_send_confirm(r);
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_receive(
    id: i32,
    path: String,
    file_num: i32,
    files: Vec<FileEntry>,
    total_size: u64,
    is_bundle: bool,
) -> Message {
    let mut action = FileAction::new();
    action.set_receive(FileTransferReceiveRequest {
        id,
        path,
        files,
        file_num,
        total_size,
        is_bundle,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_send(
    id: i32,
    r#type: JobType,
    path: String,
    file_num: i32,
    include_hidden: bool,
) -> Message {
    log::info!("new send: {}, id: {}", path, id);
    let mut action = FileAction::new();
    let t: file_transfer_send_request::FileType = r#type.into();
    action.set_send(FileTransferSendRequest {
        id,
        path,
        include_hidden,
        file_num,
        file_type: t.into(),
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_done(id: i32, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_done(FileTransferDone {
        id,
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn remove_job(id: i32, jobs: &mut Vec<TransferJob>) -> Option<TransferJob> {
    jobs.iter()
        .position(|x| x.id() == id)
        .map(|index| jobs.remove(index))
}

#[inline]
pub fn get_job(id: i32, jobs: &mut [TransferJob]) -> Option<&mut TransferJob> {
    jobs.iter_mut().find(|x| x.id() == id)
}

#[inline]
pub fn get_job_immutable(id: i32, jobs: &[TransferJob]) -> Option<&TransferJob> {
    jobs.iter().find(|x| x.id() == id)
}

pub async fn handle_read_jobs(
    jobs: &mut Vec<TransferJob>,
    stream: &mut crate::Stream,
    burst: bool,
) -> ResultType<String> {
    let mut job_log = Default::default();
    let mut finished = Vec::new();
    let burst_end = std::time::Instant::now() + READ_JOBS_BURST;

    for job in jobs.iter_mut() {
        if job.is_last_job {
            continue;
        }
        loop {
            match job.read(stream).await {
                Err(err) => {
                    stream
                        .send(&new_error(job.id(), err, job.file_num()))
                        .await?;
                }
                Ok(Some(block)) => {
                    stream.send(&new_block(block)).await?;
                    if burst && std::time::Instant::now() < burst_end {
                        continue;
                    }
                }
                Ok(None) => {
                    if job.job_completed() {
                        job_log = serialize_transfer_job(job, true, false, "");
                        finished.push(job.id());
                        match job.job_error() {
                            Some(err) => {
                                job_log = serialize_transfer_job(job, false, false, &err);
                                stream
                                    .send(&new_error(job.id(), err, job.file_num()))
                                    .await?
                            }
                            None => stream.send(&new_done(job.id(), job.file_num())).await?,
                        }
                    }
                }
            }
            break;
        }
        break;
    }

    for id in finished {
        if let Some(mut job) = remove_job(id, jobs) {
            job.data_stream.take();
        }
    }

    Ok(job_log)
}

pub fn remove_all_empty_dir(path: &Path) -> ResultType<()> {
    let fd = read_dir(path, true)?;
    for entry in fd.entries.iter() {
        match entry.entry_type.enum_value() {
            Ok(FileType::Dir) => {
                remove_all_empty_dir(&path.join(&entry.name)).ok();
            }
            Ok(FileType::DirLink) | Ok(FileType::FileLink) => {
                std::fs::remove_file(path.join(&entry.name)).ok();
            }
            _ => {}
        }
    }
    std::fs::remove_dir(path).ok();
    Ok(())
}

#[inline]
pub fn remove_file(file: &str) -> ResultType<()> {
    std::fs::remove_file(get_path(file))?;
    Ok(())
}

#[inline]
pub fn create_dir(dir: &str) -> ResultType<()> {
    std::fs::create_dir_all(get_path(dir))?;
    Ok(())
}

#[inline]
pub fn rename_file(path: &str, new_name: &str) -> ResultType<()> {
    let path = std::path::Path::new(&path);
    if path.exists() {
        let dir = path
            .parent()
            .ok_or(anyhow!("Parent directoy of {path:?} not exists"))?;
        let new_path = dir.join(&new_name);
        std::fs::rename(&path, &new_path)?;
        Ok(())
    } else {
        bail!("{path:?} not exists");
    }
}

#[inline]
pub fn transform_windows_path(entries: &mut Vec<FileEntry>) {
    for entry in entries {
        entry.name = entry.name.replace('\\', "/");
    }
}

pub enum DigestCheckResult {
    IsSame,
    NeedConfirm(FileTransferDigest),
    NoSuchFile,
}

#[inline]
pub fn is_write_need_confirmation(
    is_resume: bool,
    file_path: &str,
    digest: &FileTransferDigest,
) -> ResultType<DigestCheckResult> {
    let path = Path::new(file_path);
    let digest_file = format!("{}.digest", file_path);
    let download_file = format!("{}.download", file_path);
    if is_resume && Path::new(&digest_file).exists() && Path::new(&download_file).exists() {
        // If the digest file exists, it means the file was transferred before.
        // We can use the digest file to check whether the file is the same.
        if let Ok(content) = std::fs::read_to_string(digest_file) {
            if let Ok(local_digest) = serde_json::from_str::<FileDigest>(&content) {
                let is_identical = local_digest.modified == digest.last_modified
                    && local_digest.size == digest.file_size;
                if is_identical {
                    if let Ok(download_metadata) = std::fs::metadata(download_file) {
                        // Get the file size of the local file
                        // Only send confirmation if the file is not empty.
                        let transferred_size = download_metadata.len();
                        if transferred_size > 0 {
                            return Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
                                id: digest.id,
                                file_num: digest.file_num,
                                last_modified: digest.last_modified,
                                file_size: digest.file_size,
                                is_identical,
                                transferred_size,
                                ..Default::default()
                            }));
                        }
                    }
                }
            }
        }
    }

    if path.exists() && path.is_file() {
        let metadata = std::fs::metadata(path)?;
        let modified_time = metadata.modified()?;
        let remote_mt = Duration::from_secs(digest.last_modified);
        let local_mt = modified_time.duration_since(UNIX_EPOCH)?;
        // [Note]
        // We decide to give the decision whether to override the existing file to users,
        // which obey the behavior of the file manager in our system.
        let mut is_identical = false;
        if remote_mt == local_mt && digest.file_size == metadata.len() {
            is_identical = true;
        }
        Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
            id: digest.id,
            file_num: digest.file_num,
            last_modified: local_mt.as_secs(),
            file_size: metadata.len(),
            is_identical,
            ..Default::default()
        }))
    } else {
        // If the file does not exist, or the digest file and download file do not exist, we return NoSuchFile.
        Ok(DigestCheckResult::NoSuchFile)
    }
}

pub fn serialize_transfer_jobs(jobs: &[TransferJob]) -> String {
    let mut v = vec![];
    for job in jobs {
        let value = serde_json::to_value(job).unwrap_or_default();
        v.push(value);
    }
    serde_json::to_string(&v).unwrap_or_default()
}

pub fn serialize_transfer_job(job: &TransferJob, done: bool, cancel: bool, error: &str) -> String {
    let mut value = serde_json::to_value(job).unwrap_or_default();
    value["done"] = json!(done);
    value["cancel"] = json!(cancel);
    value["error"] = json!(error);
    serde_json::to_string(&value).unwrap_or_default()
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("htd-search-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("alpha").join("beta")).unwrap();
        dir
    }

    #[test]
    fn matches_recursively_with_relative_paths_case_insensitive() {
        let root = temp_root("basic");
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        std::fs::write(root.join("alpha").join("invoice-may.pdf"), b"x").unwrap();
        std::fs::write(root.join("alpha").join("beta").join("MAY-report.txt"), b"x").unwrap();
        let (mut hits, truncated) =
            search_dir_recursive(root.to_str().unwrap(), "may", false).unwrap();
        hits.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<String> = hits.iter().map(|e| e.name.clone()).collect();
        assert_eq!(
            names,
            vec![
                get_string(&Path::new("alpha").join("beta").join("MAY-report.txt")),
                get_string(&Path::new("alpha").join("invoice-may.pdf")),
            ]
        );
        assert!(!truncated);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn result_cap_truncates() {
        let root = temp_root("cap");
        for i in 0..(SEARCH_MAX_RESULTS + 50) {
            std::fs::write(root.join(format!("match-{}.txt", i)), b"x").unwrap();
        }
        let (hits, truncated) =
            search_dir_recursive(root.to_str().unwrap(), "match", false).unwrap();
        assert_eq!(hits.len(), SEARCH_MAX_RESULTS);
        assert!(truncated);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_are_not_followed() {
        let root = temp_root("link");
        std::fs::write(root.join("alpha").join("hit-may.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&root, root.join("alpha").join("beta").join("cycle")).unwrap();
        let (hits, truncated) =
            search_dir_recursive(root.to_str().unwrap(), "may", false).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!truncated);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_pattern_is_an_error() {
        let root = temp_root("empty");
        assert!(search_dir_recursive(root.to_str().unwrap(), "", false).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn read_dir_reports_each_entry_kind() {
        let root = std::env::temp_dir().join(format!("htd-read-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::write(root.join("photo.jpg"), b"12345").unwrap();
        std::fs::write(root.join(".hidden"), b"x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("folder"), root.join("folder-link")).unwrap();
            std::os::unix::fs::symlink(root.join("photo.jpg"), root.join("photo-link")).unwrap();
        }
        let kinds = |include_hidden: bool| -> Vec<(String, FileType, u64)> {
            let mut v: Vec<(String, FileType, u64)> = read_dir(&root, include_hidden)
                .unwrap()
                .entries
                .iter()
                .map(|e| (e.name.clone(), e.entry_type.enum_value().unwrap(), e.size))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let shown = kinds(false);
        let all = kinds(true);
        let _ = std::fs::remove_dir_all(&root);
        let mut expected = vec![
            ("folder".to_string(), FileType::Dir, 0),
            ("photo.jpg".to_string(), FileType::File, 5),
        ];
        #[cfg(unix)]
        {
            expected.push(("folder-link".to_string(), FileType::DirLink, 0));
            expected.push(("photo-link".to_string(), FileType::FileLink, 0));
        }
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(shown, expected);
        assert_eq!(all.len(), expected.len() + 1);
        assert!(all.iter().any(|e| e.0 == ".hidden" && e.1 == FileType::File));
    }

    #[test]
    fn read_dir_expands_a_leading_tilde() {
        let home = Config::get_home();
        assert_eq!(expand_home(Path::new("~")), home);
        assert_eq!(expand_home(Path::new("~/a/b")), home.join("a").join("b"));
        assert_eq!(expand_home(Path::new("~a/b")), PathBuf::from("~a/b"));
        assert_eq!(expand_home(Path::new("/a/~")), PathBuf::from("/a/~"));
        assert_eq!(read_dir(Path::new("~"), false).unwrap().path, get_string(&home));
    }
}

#[cfg(all(test, unix))]
mod private_file_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("htd-private-file-{}-{}", name, std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_private_file_is_new_and_closed_to_others() {
        let dir = scratch("new");
        let path = dir.join("file");
        write_private_file(&path, b"first").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let refused = write_private_file(&path, b"second");
        let kept = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(mode, 0o600);
        assert!(refused.is_err());
        assert_eq!(kept, b"first");
    }

    #[test]
    fn a_replaced_file_has_the_new_text_and_mode_and_no_staged_copy() {
        let dir = scratch("replace");
        let path = dir.join("file");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        replace_file(&path, b"new", 0o600).unwrap();
        let text = std::fs::read(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(text, b"new");
        assert_eq!(mode, 0o600);
        assert_eq!(names, vec![std::ffi::OsString::from("file")]);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod private_temp_dir_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn private_temp_dir_is_owned_and_closed_to_others() {
        let dir = private_temp_dir();
        let meta = std::fs::symlink_metadata(&dir).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.uid(), unsafe { crate::libc::geteuid() });
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_ne!(dir, std::env::temp_dir());
    }

    #[test]
    fn folder_of_another_owner_is_refused() {
        if unsafe { crate::libc::geteuid() } != 0 {
            return;
        }
        let dir = std::env::temp_dir().join(format!("htd-private-dir-test-{}", random_suffix()));
        std::fs::create_dir(&dir).unwrap();
        let c_path = std::ffi::CString::new(dir.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { crate::libc::chown(c_path.as_ptr(), 65534, 65534) }, 0);
        assert!(!owned_private_dir(&dir));
        std::fs::remove_dir(&dir).ok();
    }

    #[test]
    fn symlink_to_a_folder_is_refused() {
        let target = std::env::temp_dir().join(format!("htd-private-dir-target-{}", random_suffix()));
        let link = std::env::temp_dir().join(format!("htd-private-dir-link-{}", random_suffix()));
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!owned_private_dir(&link));
        std::fs::remove_file(&link).ok();
        std::fs::remove_dir(&target).ok();
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{}-{}", name, random_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn receiver_job(id: i32, dir: &Path) -> TransferJob {
        receiver_job_named(id, dir, "file.txt")
    }

    fn receiver_job_named(id: i32, dir: &Path, name: &str) -> TransferJob {
        receiver_job_with(id, dir, &[name])
    }

    fn receiver_job_with(id: i32, dir: &Path, names: &[&str]) -> TransferJob {
        let entries = names
            .iter()
            .map(|name| FileEntry {
                name: (*name).to_owned(),
                size: 100,
                ..Default::default()
            })
            .collect();
        TransferJob::new_write(
            id,
            JobType::Generic,
            "/remote".to_owned(),
            DataSource::FilePath(dir.to_path_buf()),
            0,
            false,
            false,
            entries,
            false,
        )
    }

    fn resume_request(id: i32, offset: u32) -> FileTransferSendConfirmRequest {
        FileTransferSendConfirmRequest {
            id,
            file_num: 0,
            union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)),
            ..Default::default()
        }
    }

    fn block(id: i32, data: &[u8]) -> FileTransferBlock {
        block_for(id, 0, data)
    }

    fn block_for(id: i32, file_num: i32, data: &[u8]) -> FileTransferBlock {
        FileTransferBlock {
            id,
            file_num,
            data: data.to_vec().into(),
            ..Default::default()
        }
    }

    async fn flush_open_file(job: &mut TransferJob) {
        if let Some(DataStream::FileStream(file)) = job.data_stream.as_mut() {
            file.sync_all().await.unwrap();
        }
    }

    fn staging_files_left(dir: &Path) -> Vec<String> {
        let mut left = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let name = get_string(&path);
                    if name.ends_with(".download") || name.ends_with(".digest") {
                        left.push(name);
                    }
                }
            }
        }
        left
    }

    #[tokio::test]
    async fn file_before_an_empty_folder_gets_its_final_name() {
        let dir = temp_dir("hoptodesk-empty-folder-middle");
        let mut job = receiver_job_with(8, &dir, &["big.bin", "empty/", "sub/a.txt"]);
        job.write(block_for(8, 0, b"big")).await.unwrap();
        job.write(block_for(8, 1, b"")).await.unwrap();
        job.write(block_for(8, 2, b"small")).await.unwrap();
        flush_open_file(&mut job).await;
        job.modify_time();
        drop(job);
        assert_eq!(std::fs::read(dir.join("big.bin")).unwrap(), b"big");
        assert_eq!(std::fs::read(dir.join("sub").join("a.txt")).unwrap(), b"small");
        assert!(dir.join("empty").is_dir());
        assert!(staging_files_left(&dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn file_before_a_trailing_empty_folder_gets_its_final_name() {
        let dir = temp_dir("hoptodesk-empty-folder-last");
        let mut job = receiver_job_with(9, &dir, &["a.txt", "zz/"]);
        job.write(block_for(9, 0, b"small")).await.unwrap();
        job.write(block_for(9, 1, b"")).await.unwrap();
        job.modify_time();
        drop(job);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"small");
        assert!(dir.join("zz").is_dir());
        assert!(staging_files_left(&dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resume_offset_above_u32_is_refused() {
        assert_eq!(check_resume_offset(7).unwrap(), 7);
        assert_eq!(check_resume_offset(MAX_RESUME_OFFSET).unwrap(), u32::MAX);
        assert!(check_resume_offset(MAX_RESUME_OFFSET + 1).is_err());
    }

    #[tokio::test]
    async fn write_keeps_staging_data_when_resume_offset_was_not_applied() {
        let dir = temp_dir("hoptodesk-resume-mismatch");
        let staging = dir.join("file.txt.download");
        std::fs::write(&staging, b"partial").unwrap();
        std::fs::write(dir.join("file.txt.digest"), "{}").unwrap();
        let mut job = receiver_job(1, &dir);
        assert!(job.confirm(&resume_request(1, 1000)).await);
        assert!(job.write(block(1, b"tail")).await.is_err());
        assert_eq!(std::fs::read(&staging).unwrap(), b"partial");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn write_resumes_at_confirmed_offset() {
        let dir = temp_dir("hoptodesk-resume-ok");
        let staging = dir.join("file.txt.download");
        std::fs::write(&staging, b"prefix-").unwrap();
        std::fs::write(dir.join("file.txt.digest"), "{}").unwrap();
        let mut job = receiver_job(2, &dir);
        assert!(job.confirm(&resume_request(2, 7)).await);
        job.write(block(2, b"tail")).await.unwrap();
        flush_open_file(&mut job).await;
        drop(job);
        assert_eq!(std::fs::read(&staging).unwrap(), b"prefix-tail");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resume_does_not_write_through_symlinked_staging_file() {
        let dir = temp_dir("hoptodesk-resume-symlink");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"victim").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("file.txt.download")).unwrap();
        std::fs::write(dir.join("file.txt.digest"), "{}").unwrap();
        let mut job = receiver_job(3, &dir);
        assert!(job.confirm(&resume_request(3, 6)).await);
        assert!(job.write(block(3, b"tail")).await.is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"victim");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_open_refuses_symlink() {
        let dir = temp_dir("hoptodesk-staging-symlink");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"victim").unwrap();
        let link = dir.join("file.txt.download");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(open_write_no_follow(&link, true).await.is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"victim");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn digest_write_does_not_follow_a_dangling_symlink() {
        let dir = temp_dir("hoptodesk-digest-symlink");
        let outside = temp_dir("hoptodesk-digest-outside");
        let planted = outside.join("planted.txt");
        std::os::unix::fs::symlink(&planted, dir.join("file.txt.digest")).unwrap();
        let mut job = receiver_job(4, &dir);
        job.write(block(4, b"data")).await.unwrap();
        drop(job);
        assert!(!planted.exists());
        assert!(!std::fs::symlink_metadata(dir.join("file.txt.digest"))
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resume_refuses_a_symlinked_parent_folder() {
        let dir = temp_dir("hoptodesk-resume-parent");
        let outside = temp_dir("hoptodesk-resume-parent-outside");
        std::fs::write(outside.join("file.txt.download"), b"prefix-").unwrap();
        std::fs::write(outside.join("file.txt.digest"), "{}").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("sub")).unwrap();
        let mut job = receiver_job_named(5, &dir, "sub/file.txt");
        assert!(job.confirm(&resume_request(5, 7)).await);
        assert!(job.write(block(5, b"tail")).await.is_err());
        assert_eq!(std::fs::read(outside.join("file.txt.download")).unwrap(), b"prefix-");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_parent_folder_is_refused() {
        let dir = temp_dir("hoptodesk-parent-symlink");
        let outside = temp_dir("hoptodesk-parent-outside");
        std::os::unix::fs::symlink(&outside, dir.join("sub")).unwrap();
        assert!(join_validated_path(&dir, "sub/file.txt").is_err());
        assert!(join_validated_path(&dir, "other/file.txt").is_ok());
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&outside).ok();
    }
}
