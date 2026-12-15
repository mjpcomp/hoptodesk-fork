use hbb_common::{
    config::{Config, APP_NAME},
    libc, log,
};
use std::{
    ffi::CString,
    fs::File,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::Path,
};

const ROOT: u32 = 0;
const MODE_OF_A_STORED_FILE: u32 = 0o600;
const MODE_BITS: u32 = 0o7777;
const LARGEST_SETTINGS_FILE: u64 = 1024 * 1024;
const NANOS_PER_SECOND: i128 = 1_000_000_000;
const LONGEST_STORE_NANOS: i128 = 2 * NANOS_PER_SECOND;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Refusal {
    FolderIsALink,
    FolderBelongsToHolder,
    FolderBelongsToAnotherUser,
    IsALink,
    IsNoPlainFile,
    BelongsToAThirdUser,
    HasSeveralNames,
    HasAnotherMode,
    IsTooLarge,
    ChangedAfterItsLastWrite,
    HoldsNoIdentity,
    CouldNotBeRead,
    OwnerDidNotChange,
}

impl Refusal {
    fn reason(self) -> &'static str {
        match self {
            Refusal::FolderIsALink => "its folder is a symbolic link",
            Refusal::FolderBelongsToHolder => "its folder belongs to root, so no user is known to give it to",
            Refusal::FolderBelongsToAnotherUser => "its folder does not belong to the user of this session",
            Refusal::IsALink => "it is a symbolic link",
            Refusal::IsNoPlainFile => "it is not a regular file",
            Refusal::BelongsToAThirdUser => "it belongs to a user who does not own the folder",
            Refusal::HasSeveralNames => "it has more than one hard link",
            Refusal::HasAnotherMode => "its mode is not the 0600 that the app writes",
            Refusal::IsTooLarge => "it is larger than a settings file",
            Refusal::ChangedAfterItsLastWrite => "it was linked, moved or changed after its last write",
            Refusal::HoldsNoIdentity => "it does not hold this app's ID and key pair",
            Refusal::CouldNotBeRead => "it could not be opened or read",
            Refusal::OwnerDidNotChange => "its owner could not be changed",
        }
    }
}

fn nanos(seconds: i64, nanoseconds: i64) -> i128 {
    seconds as i128 * NANOS_PER_SECOND + nanoseconds as i128
}

#[derive(Debug, PartialEq, Clone, Copy)]
struct Seen {
    owner: u32,
    links: u64,
    regular: bool,
    mode: u32,
    size: u64,
    nanos_from_write_to_change: i128,
}

impl Seen {
    fn of(file: &File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        Some(Self {
            owner: meta.uid(),
            links: meta.nlink(),
            regular: meta.file_type().is_file(),
            mode: meta.mode() & MODE_BITS,
            size: meta.len(),
            nanos_from_write_to_change: nanos(meta.ctime(), meta.ctime_nsec()) - nanos(meta.mtime(), meta.mtime_nsec()),
        })
    }
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Verdict {
    Healthy,
    Held,
    Refused(Refusal),
}

fn folder_refusal(folder_owner: u32, holder: u32, session_user: Option<u32>) -> Option<Refusal> {
    if folder_owner == holder {
        return Some(Refusal::FolderBelongsToHolder);
    }
    if session_user.map_or(false, |user| user != folder_owner) {
        return Some(Refusal::FolderBelongsToAnotherUser);
    }
    None
}

fn verdict(seen: &Seen, folder_owner: u32, holder: u32) -> Verdict {
    if !seen.regular {
        return Verdict::Refused(Refusal::IsNoPlainFile);
    }
    if seen.owner == folder_owner {
        return Verdict::Healthy;
    }
    if seen.owner != holder {
        return Verdict::Refused(Refusal::BelongsToAThirdUser);
    }
    if seen.links != 1 {
        return Verdict::Refused(Refusal::HasSeveralNames);
    }
    if seen.mode != MODE_OF_A_STORED_FILE {
        return Verdict::Refused(Refusal::HasAnotherMode);
    }
    if seen.size > LARGEST_SETTINGS_FILE {
        return Verdict::Refused(Refusal::IsTooLarge);
    }
    if !(0..=LONGEST_STORE_NANOS).contains(&seen.nanos_from_write_to_change) {
        return Verdict::Refused(Refusal::ChangedAfterItsLastWrite);
    }
    Verdict::Held
}

fn opened(fd: libc::c_int) -> std::io::Result<File> {
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_folder(dir: &Path) -> std::io::Result<File> {
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    opened(unsafe { libc::open(path.as_ptr(), flags) })
}

fn open_in(folder: &File, name: &str) -> std::io::Result<File> {
    let name = CString::new(name)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;
    opened(unsafe { libc::openat(folder.as_raw_fd(), name.as_ptr(), flags) })
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).map_or(false, |meta| meta.file_type().is_symlink())
}

fn text_of(file: &mut File) -> Result<String, Refusal> {
    let mut bytes = Vec::new();
    file.take(LARGEST_SETTINGS_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Refusal::CouldNotBeRead)?;
    if bytes.len() as u64 > LARGEST_SETTINGS_FILE {
        return Err(Refusal::IsTooLarge);
    }
    String::from_utf8(bytes).map_err(|_| Refusal::HoldsNoIdentity)
}

fn held_file(folder: &File, name: &str, folder_owner: u32, holder: u32) -> Result<Option<File>, Refusal> {
    let mut file = match open_in(folder, name) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)) => {
            return Err(Refusal::IsALink)
        }
        Err(_) => return Err(Refusal::CouldNotBeRead),
    };
    let seen = Seen::of(&file).ok_or(Refusal::CouldNotBeRead)?;
    match verdict(&seen, folder_owner, holder) {
        Verdict::Healthy => return Ok(None),
        Verdict::Refused(refusal) => return Err(refusal),
        Verdict::Held => {}
    }
    if !Config::text_holds_identity(&text_of(&mut file)?) {
        return Err(Refusal::HoldsNoIdentity);
    }
    Ok(Some(file))
}

fn hand_over(file: &File, new_owner: u32) -> Result<(), Refusal> {
    let changed = unsafe { libc::fchown(file.as_raw_fd(), new_owner, libc::gid_t::MAX) } == 0;
    let owner_now = file.metadata().map(|meta| meta.uid()).ok();
    if changed && owner_now == Some(new_owner) {
        Ok(())
    } else {
        Err(Refusal::OwnerDidNotChange)
    }
}

fn settings_file_name() -> String {
    format!("{}.toml", *APP_NAME.read().unwrap())
}

fn give_back_in(dir: &Path, holder: u32, session_user: Option<u32>) -> Result<Option<u32>, Refusal> {
    let folder = match open_folder(dir) {
        Ok(folder) => folder,
        Err(_) if is_link(dir) => return Err(Refusal::FolderIsALink),
        Err(err) if matches!(err.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENOTDIR)) => return Ok(None),
        Err(_) => return Err(Refusal::CouldNotBeRead),
    };
    let folder_owner = folder.metadata().map_err(|_| Refusal::CouldNotBeRead)?.uid();
    if let Some(refusal) = folder_refusal(folder_owner, holder, session_user) {
        return Err(refusal);
    }
    let Some(file) = held_file(&folder, &settings_file_name(), folder_owner, holder)? else {
        return Ok(None);
    };
    hand_over(&file, folder_owner)?;
    Ok(Some(folder_owner))
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Outcome {
    NothingToGiveBack,
    GaveBack,
    Refused,
}

pub fn give_back(dir: &Path, session_user: Option<u32>) -> Outcome {
    if !crate::platform::runs_as_root() {
        return Outcome::NothingToGiveBack;
    }
    let file = dir.join(settings_file_name());
    match give_back_in(dir, ROOT, session_user) {
        Ok(Some(user)) => {
            log::info!(
                "Gave '{}' back to user {}: a root command of an older version left it owned by root",
                file.display(),
                user
            );
            Outcome::GaveBack
        }
        Ok(None) => Outcome::NothingToGiveBack,
        Err(refusal) => {
            log::warn!("Did not give '{}' back to its user: {}", file.display(), refusal.reason());
            Outcome::Refused
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const IDENTITY: &str = "id = '100000001'\nkey_pair = [[1, 2], [3, 4]]\n";
    const A_USER: u32 = 501;
    const ANOTHER_USER: u32 = 502;

    fn me() -> u32 {
        unsafe { libc::geteuid() }
    }

    fn not_me() -> u32 {
        me() + 1
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "htd-give-back-{}-{}-{}",
                name,
                std::process::id(),
                hbb_common::rand::random::<u64>()
            ));
            std::fs::create_dir_all(dir.join("settings")).unwrap();
            Self(dir)
        }

        fn settings(&self) -> PathBuf {
            self.0.join("settings")
        }

        fn settings_file(&self) -> PathBuf {
            self.settings().join(settings_file_name())
        }

        fn stored(&self, path: &Path, text: &str, mode: u32) {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        fn written_a_minute_ago(&self, path: &Path) {
            let a_minute_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
            File::options().write(true).open(path).unwrap().set_modified(a_minute_ago).unwrap();
        }

        fn held(&self, folder_owner: u32, holder: u32) -> Result<Option<File>, Refusal> {
            let folder = open_folder(&self.settings()).unwrap();
            held_file(&folder, &settings_file_name(), folder_owner, holder)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn seen() -> Seen {
        Seen { owner: ROOT, links: 1, regular: true, mode: 0o600, size: 400, nanos_from_write_to_change: 3_000_000 }
    }

    #[test]
    fn a_folder_of_root_or_of_another_user_is_refused() {
        assert_eq!(folder_refusal(ROOT, ROOT, None), Some(Refusal::FolderBelongsToHolder));
        assert_eq!(folder_refusal(ROOT, ROOT, Some(A_USER)), Some(Refusal::FolderBelongsToHolder));
        assert_eq!(folder_refusal(A_USER, ROOT, Some(ANOTHER_USER)), Some(Refusal::FolderBelongsToAnotherUser));
        assert_eq!(folder_refusal(A_USER, ROOT, Some(A_USER)), None);
        assert_eq!(folder_refusal(A_USER, ROOT, None), None);
    }

    #[test]
    fn only_a_single_root_owned_0600_file_is_held() {
        assert_eq!(verdict(&seen(), A_USER, ROOT), Verdict::Held);
        assert_eq!(verdict(&Seen { owner: A_USER, ..seen() }, A_USER, ROOT), Verdict::Healthy);
        assert_eq!(
            verdict(&Seen { owner: ANOTHER_USER, ..seen() }, A_USER, ROOT),
            Verdict::Refused(Refusal::BelongsToAThirdUser)
        );
        assert_eq!(verdict(&Seen { links: 2, ..seen() }, A_USER, ROOT), Verdict::Refused(Refusal::HasSeveralNames));
        assert_eq!(verdict(&Seen { links: 0, ..seen() }, A_USER, ROOT), Verdict::Refused(Refusal::HasSeveralNames));
        assert_eq!(verdict(&Seen { regular: false, ..seen() }, A_USER, ROOT), Verdict::Refused(Refusal::IsNoPlainFile));
        for mode in [0o644, 0o640, 0o400, 0o4600, 0o2600, 0o1600, 0o700] {
            assert_eq!(verdict(&Seen { mode, ..seen() }, A_USER, ROOT), Verdict::Refused(Refusal::HasAnotherMode));
        }
        assert_eq!(
            verdict(&Seen { size: LARGEST_SETTINGS_FILE + 1, ..seen() }, A_USER, ROOT),
            Verdict::Refused(Refusal::IsTooLarge)
        );
    }

    #[test]
    fn a_file_changed_later_than_its_store_takes_is_refused() {
        for nanos in [0, LONGEST_STORE_NANOS] {
            assert_eq!(verdict(&Seen { nanos_from_write_to_change: nanos, ..seen() }, A_USER, ROOT), Verdict::Held);
        }
        for nanos in [-1, LONGEST_STORE_NANOS + 1, 3600 * NANOS_PER_SECOND] {
            assert_eq!(
                verdict(&Seen { nanos_from_write_to_change: nanos, ..seen() }, A_USER, ROOT),
                Verdict::Refused(Refusal::ChangedAfterItsLastWrite)
            );
        }
    }

    #[test]
    fn a_file_linked_in_long_after_its_last_write_is_refused_with_one_link() {
        let scratch = Scratch::new("late-link");
        let elsewhere = scratch.0.join("elsewhere.toml");
        scratch.stored(&elsewhere, IDENTITY, 0o600);
        scratch.written_a_minute_ago(&elsewhere);
        std::fs::hard_link(&elsewhere, scratch.settings_file()).unwrap();
        std::fs::remove_file(&elsewhere).unwrap();
        assert_eq!(std::fs::metadata(scratch.settings_file()).unwrap().nlink(), 1);
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::ChangedAfterItsLastWrite);
    }

    #[test]
    fn a_file_moved_in_long_after_its_last_write_is_refused() {
        let scratch = Scratch::new("late-move");
        let elsewhere = scratch.0.join("elsewhere.toml");
        scratch.stored(&elsewhere, IDENTITY, 0o600);
        scratch.written_a_minute_ago(&elsewhere);
        std::fs::rename(&elsewhere, scratch.settings_file()).unwrap();
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::ChangedAfterItsLastWrite);
    }

    #[test]
    fn a_held_settings_file_with_an_identity_is_accepted() {
        let scratch = Scratch::new("held");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert!(scratch.held(not_me(), me()).unwrap().is_some());
    }

    #[test]
    fn a_missing_file_and_a_file_of_the_folder_owner_are_left_alone() {
        let scratch = Scratch::new("healthy");
        assert!(scratch.held(not_me(), me()).unwrap().is_none());
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert!(scratch.held(me(), not_me()).unwrap().is_none());
    }

    #[test]
    fn a_file_of_a_third_user_is_refused() {
        let scratch = Scratch::new("third");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert_eq!(scratch.held(not_me(), not_me() + 1).unwrap_err(), Refusal::BelongsToAThirdUser);
    }

    #[test]
    fn a_symbolic_link_is_refused() {
        let scratch = Scratch::new("symlink");
        let target = scratch.0.join("target.toml");
        scratch.stored(&target, IDENTITY, 0o600);
        std::os::unix::fs::symlink(&target, scratch.settings_file()).unwrap();
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::IsALink);
    }

    #[test]
    fn a_file_with_two_links_is_refused() {
        let scratch = Scratch::new("hardlink");
        let target = scratch.0.join("target.toml");
        scratch.stored(&target, IDENTITY, 0o600);
        std::fs::hard_link(&target, scratch.settings_file()).unwrap();
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::HasSeveralNames);
    }

    #[test]
    fn a_file_that_is_not_this_apps_settings_is_refused() {
        let scratch = Scratch::new("content");
        for text in ["", "[registry]\ntoken = 'example'\n", "id = '100000001'\n", "not toml at all {"] {
            scratch.stored(&scratch.settings_file(), text, 0o600);
            assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::HoldsNoIdentity);
        }
        std::fs::write(scratch.settings_file(), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::HoldsNoIdentity);
    }

    #[test]
    fn a_file_with_another_mode_is_refused() {
        let scratch = Scratch::new("mode");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o644);
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::HasAnotherMode);
    }

    #[test]
    fn a_named_pipe_is_refused_without_waiting() {
        let scratch = Scratch::new("pipe");
        let path = CString::new(scratch.settings_file().as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::IsNoPlainFile);
    }

    #[test]
    fn a_folder_named_like_the_file_is_refused() {
        let scratch = Scratch::new("folder-as-file");
        std::fs::create_dir(scratch.settings_file()).unwrap();
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::IsNoPlainFile);
    }

    #[test]
    fn a_file_larger_than_the_limit_is_refused() {
        let scratch = Scratch::new("large");
        let text = format!("{}{}", IDENTITY, "#".repeat(LARGEST_SETTINGS_FILE as usize));
        scratch.stored(&scratch.settings_file(), &text, 0o600);
        assert_eq!(scratch.held(not_me(), me()).unwrap_err(), Refusal::IsTooLarge);
    }

    #[test]
    fn a_folder_of_the_holder_is_refused() {
        let scratch = Scratch::new("folder-owner");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert_eq!(give_back_in(&scratch.settings(), me(), None).unwrap_err(), Refusal::FolderBelongsToHolder);
    }

    #[test]
    fn a_folder_of_another_user_than_the_session_user_is_refused() {
        let scratch = Scratch::new("session-user");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert_eq!(
            give_back_in(&scratch.settings(), not_me(), Some(not_me())).unwrap_err(),
            Refusal::FolderBelongsToAnotherUser
        );
        assert_eq!(give_back_in(&scratch.settings(), not_me(), Some(me())), Ok(None));
    }

    #[test]
    fn a_linked_folder_is_refused_and_a_missing_one_is_skipped() {
        let scratch = Scratch::new("folder-link");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(scratch.settings(), &link).unwrap();
        assert_eq!(give_back_in(&link, not_me(), None).unwrap_err(), Refusal::FolderIsALink);
        assert_eq!(give_back_in(&scratch.0.join("missing"), not_me(), None), Ok(None));
        assert_eq!(give_back_in(&scratch.settings_file().join("below-a-file"), not_me(), None), Ok(None));
        assert_eq!(give_back_in(&scratch.settings_file(), not_me(), None), Ok(None));
    }

    #[test]
    fn a_folder_that_cannot_be_opened_is_refused() {
        if me() == ROOT {
            return;
        }
        let scratch = Scratch::new("closed-folder");
        std::fs::set_permissions(scratch.settings(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let outcome = give_back_in(&scratch.settings(), not_me(), None);
        std::fs::set_permissions(scratch.settings(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(outcome.unwrap_err(), Refusal::CouldNotBeRead);
    }

    #[test]
    fn hand_over_changes_the_owner_of_the_open_file_only() {
        let scratch = Scratch::new("hand-over");
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        let file = scratch.held(not_me(), me()).unwrap().unwrap();
        assert_eq!(hand_over(&file, me()), Ok(()));
        if me() != ROOT {
            assert_eq!(hand_over(&file, not_me()), Err(Refusal::OwnerDidNotChange));
        }
        assert_eq!(std::fs::read_to_string(scratch.settings_file()).unwrap(), IDENTITY);
    }

    #[test]
    #[ignore = "needs root: run with --ignored in a root shell"]
    fn root_gives_a_held_file_back_and_leaves_links_alone() {
        assert_eq!(me(), ROOT);
        let user = 12345;
        let owner_of = |path: &Path| std::fs::symlink_metadata(path).unwrap().uid();
        let scratch = Scratch::new("as-root");
        std::os::unix::fs::chown(scratch.settings(), Some(user), Some(user)).unwrap();
        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert_eq!(give_back_in(&scratch.settings(), ROOT, Some(user)), Ok(Some(user)));
        assert_eq!(owner_of(&scratch.settings_file()), user);
        assert_eq!(std::fs::read_to_string(scratch.settings_file()).unwrap(), IDENTITY);
        assert_eq!(give_back_in(&scratch.settings(), ROOT, Some(user)), Ok(None));

        let secret = scratch.0.join("secret.toml");
        scratch.stored(&secret, IDENTITY, 0o600);
        std::fs::remove_file(scratch.settings_file()).unwrap();
        std::os::unix::fs::symlink(&secret, scratch.settings_file()).unwrap();
        std::os::unix::fs::lchown(scratch.settings_file(), Some(user), Some(user)).unwrap();
        assert_eq!(give_back_in(&scratch.settings(), ROOT, Some(user)).unwrap_err(), Refusal::IsALink);
        assert_eq!(owner_of(&secret), ROOT);

        std::fs::remove_file(scratch.settings_file()).unwrap();
        std::fs::hard_link(&secret, scratch.settings_file()).unwrap();
        assert_eq!(give_back_in(&scratch.settings(), ROOT, Some(user)).unwrap_err(), Refusal::HasSeveralNames);
        assert_eq!(owner_of(&secret), ROOT);

        scratch.written_a_minute_ago(&secret);
        std::fs::remove_file(scratch.settings_file()).unwrap();
        std::fs::hard_link(&secret, scratch.settings_file()).unwrap();
        std::fs::remove_file(&secret).unwrap();
        assert_eq!(
            give_back_in(&scratch.settings(), ROOT, Some(user)).unwrap_err(),
            Refusal::ChangedAfterItsLastWrite
        );
        assert_eq!(owner_of(&scratch.settings_file()), ROOT);

        std::fs::remove_file(scratch.settings_file()).unwrap();
        scratch.stored(&scratch.settings_file(), "[registry]\ntoken = 'example'\n", 0o600);
        assert_eq!(give_back_in(&scratch.settings(), ROOT, Some(user)).unwrap_err(), Refusal::HoldsNoIdentity);
        assert_eq!(owner_of(&scratch.settings_file()), ROOT);

        scratch.stored(&scratch.settings_file(), IDENTITY, 0o600);
        assert_eq!(
            give_back_in(&scratch.settings(), ROOT, Some(user + 1)).unwrap_err(),
            Refusal::FolderBelongsToAnotherUser
        );
        std::os::unix::fs::chown(scratch.settings(), Some(ROOT), Some(ROOT)).unwrap();
        assert_eq!(give_back_in(&scratch.settings(), ROOT, None).unwrap_err(), Refusal::FolderBelongsToHolder);
        assert_eq!(owner_of(&scratch.settings_file()), ROOT);
    }
}
