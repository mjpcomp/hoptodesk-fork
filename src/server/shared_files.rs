use super::user_link::{self, UserLink};
use crate::{
    ipc::{self, Data, DataSessionAgent},
    shared_mac::LinkKind,
};
use hbb_common::{
    bytes::Bytes,
    fs::{self, DataSource, JobType, TransferJob},
    get_version_number, log,
    message_proto::*,
    protobuf::Message as _,
    tokio::{
        self,
        sync::mpsc,
        time::{sleep, Duration},
    },
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

const READ_JOB_PAUSE: Duration = Duration::from_millis(1);
const WRITE_BACKLOG_WAIT: Duration = Duration::from_millis(20);
const MAX_WRITE_BACKLOG: usize = 16 * 1024 * 1024;
const MAX_FILE_SESSIONS: usize = 4;
const BLOCK_QUEUE: usize = 4;
const DUPLEX_BYTES: usize = 1024 * 1024;

pub type FilesLink = UserLink;

pub async fn open(conn_id: i32, peer_version: String) -> Result<FilesLink, &'static str> {
    let asked = Data::SessionAgent(DataSessionAgent::Files { conn_id, peer_version });
    let (uid, conn) = user_link::claim(conn_id, LinkKind::Files, asked, |answer| {
        matches!(answer, Data::SessionAgent(DataSessionAgent::FilesReady))
    })
    .await?;
    log::info!("#{} file transfer runs as user {}", conn_id, uid);
    Ok(UserLink::start(conn_id, uid, conn, user_may_send, viewer_may_send))
}

pub fn user_may_send(msg: &Message) -> bool {
    match &msg.union {
        Some(message::Union::FileResponse(_)) => true,
        Some(message::Union::FileAction(action)) => {
            matches!(action.union, Some(file_action::Union::SendConfirm(_)))
        }
        _ => false,
    }
}

pub fn viewer_may_send(msg: &Message) -> bool {
    match &msg.union {
        Some(message::Union::FileAction(fa)) => match &fa.union {
            Some(file_action::Union::Send(s)) => JobType::from_proto(s.file_type) == JobType::Generic,
            Some(_) => true,
            None => false,
        },
        Some(message::Union::FileResponse(_)) => true,
        _ => false,
    }
}

pub fn read_dir_message(dir: &str, include_hidden: bool) -> Message {
    let mut action = FileAction::new();
    action.set_read_dir(ReadDir {
        path: dir.to_owned(),
        include_hidden,
        ..Default::default()
    });
    let mut msg = Message::new();
    msg.set_file_action(action);
    msg
}

pub fn listed_download(msg: &Message) -> Option<(i32, Vec<(String, i64)>)> {
    let Some(message::Union::FileResponse(response)) = &msg.union else {
        return None;
    };
    let Some(file_response::Union::Dir(dir)) = &response.union else {
        return None;
    };
    Some((dir.id, dir.entries.iter().map(|f| (f.name.clone(), f.size as i64)).collect()))
}

pub fn start_user_side(uid: u32) {
    std::thread::spawn(move || {
        user_link::run_user_side(
            uid,
            "File transfer",
            2,
            user_link::offer(
                uid,
                "file transfer",
                |sid| Data::SessionAgent(DataSessionAgent::FilesHello { sid }),
                |asked| match asked {
                    Data::SessionAgent(DataSessionAgent::Files { conn_id, peer_version }) => Some((conn_id, peer_version)),
                    _ => None,
                },
                Some(|| Data::SessionAgent(DataSessionAgent::FilesReady)),
                MAX_FILE_SESSIONS,
                1,
                |conn, conn_id, peer_version: String| async move { serve_files(conn, conn_id, &peer_version).await },
            ),
        )
    });
}

enum ReadOrder {
    New(TransferJob),
    Cancel(i32),
    Confirm(FileTransferSendConfirmRequest),
}

struct Peer {
    conn_id: i32,
    overwrite_detection: bool,
    bundle: bool,
}

async fn serve_files(conn: ipc::CaptureHost, conn_id: i32, peer_version: &str) {
    let version = get_version_number(peer_version);
    let peer = Peer {
        conn_id,
        overwrite_detection: fs::can_enable_overwrite_detection(version),
        bundle: fs::can_bundle_transfer(version),
    };
    let (mut reader, mut writer) = conn.split();
    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<Data>();
    let (block_tx, mut block_rx) = mpsc::channel::<Bytes>(BLOCK_QUEUE);
    let (fs_tx, mut fs_rx) = mpsc::unbounded_channel::<ipc::FS>();
    let (order_tx, order_rx) = mpsc::unbounded_channel::<ReadOrder>();
    let backlog = Arc::new(AtomicUsize::new(0));

    let fs_reply = reply_tx.clone();
    let fs_backlog = backlog.clone();
    tokio::spawn(async move {
        let mut write_jobs: Vec<TransferJob> = Vec::new();
        while let Some(order) = fs_rx.recv().await {
            let written = match &order {
                ipc::FS::WriteBlock { data, .. } => data.len(),
                _ => 0,
            };
            crate::ui_cm_interface::handle_fs(order, &mut write_jobs, &fs_reply, None).await;
            fs_backlog.fetch_sub(written, Ordering::SeqCst);
        }
    });

    let (jobs_end, pump_end) = tokio::io::duplex(DUPLEX_BYTES);
    tokio::spawn(run_read_jobs(order_rx, jobs_end, fs_tx.clone()));
    tokio::spawn(async move {
        let mut pump = hbb_common::Stream::from(pump_end, no_address());
        while let Some(Ok(frame)) = pump.next().await {
            if block_tx.send(frame.freeze()).await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        loop {
            let raw: Bytes = tokio::select! {
                biased;
                Some(reply) = reply_rx.recv() => match reply {
                    Data::RawMessage(raw) => raw.into(),
                    _ => continue,
                },
                Some(block) = block_rx.recv() => block,
                else => break,
            };
            if writer.send_raw(raw).await.is_err() {
                break;
            }
        }
    });

    while let Ok(raw) = reader.next_raw().await {
        let Ok(msg) = Message::parse_from_bytes(&raw) else {
            continue;
        };
        match msg.union {
            Some(message::Union::FileAction(action)) => {
                act(action, &peer, &fs_tx, &order_tx, &reply_tx);
            }
            Some(message::Union::FileResponse(response)) => {
                while is_a_block(&response) && backlog.load(Ordering::SeqCst) >= MAX_WRITE_BACKLOG {
                    sleep(WRITE_BACKLOG_WAIT).await;
                }
                if let Some(order) = write_order(response, &backlog) {
                    fs_tx.send(order).ok();
                }
            }
            _ => {}
        }
    }
}

fn no_address() -> std::net::SocketAddr {
    std::net::SocketAddr::from(([0, 0, 0, 0], 0))
}

fn reply(msg: Message, tx: &mpsc::UnboundedSender<Data>) {
    crate::ui_cm_interface::send_raw(msg, tx);
}

fn act(
    action: FileAction,
    peer: &Peer,
    fs_tx: &mpsc::UnboundedSender<ipc::FS>,
    order_tx: &mpsc::UnboundedSender<ReadOrder>,
    reply_tx: &mpsc::UnboundedSender<Data>,
) {
    match action.union {
        Some(file_action::Union::ReadDir(rd)) => {
            let dir = if crate::common::is_peer_path_allowed(&rd.path, true) {
                rd.path
            } else {
                String::new()
            };
            fs_tx.send(ipc::FS::ReadDir { dir, include_hidden: rd.include_hidden }).ok();
        }
        Some(file_action::Union::ReadEmptyDirs(rd)) => {
            fs_tx.send(ipc::FS::ReadEmptyDirs { dir: rd.path, include_hidden: rd.include_hidden }).ok();
        }
        Some(file_action::Union::SearchDir(s)) => {
            fs_tx
                .send(ipc::FS::SearchDir {
                    id: s.id,
                    dir: s.path,
                    pattern: s.pattern,
                    include_hidden: s.include_hidden,
                })
                .ok();
        }
        Some(file_action::Union::AllFiles(f)) => {
            let tx = reply_tx.clone();
            tokio::task::spawn_blocking(move || match fs::get_recursive_files(&f.path, f.include_hidden) {
                Ok(files) => reply(fs::new_dir(f.id, f.path, files), &tx),
                Err(err) => reply(fs::new_error(f.id, err, -1), &tx),
            });
        }
        Some(file_action::Union::Send(s)) => {
            if JobType::from_proto(s.file_type) != JobType::Generic {
                return;
            }
            match TransferJob::new_read(
                s.id,
                JobType::Generic,
                String::new(),
                DataSource::FilePath(PathBuf::from(&s.path)),
                s.file_num,
                s.include_hidden,
                false,
                peer.overwrite_detection,
                peer.bundle,
            ) {
                Err(err) => reply(fs::new_error(s.id, err, 0), reply_tx),
                Ok(mut job) => {
                    reply(fs::new_dir2(s.id, s.path, job.files().to_vec(), job.is_bundle()), reply_tx);
                    job.is_remote = true;
                    job.conn_id = peer.conn_id;
                    order_tx.send(ReadOrder::New(job)).ok();
                }
            }
        }
        Some(file_action::Union::Receive(r)) => {
            fs_tx
                .send(ipc::FS::NewWrite {
                    path: r.path,
                    id: r.id,
                    file_num: r.file_num,
                    files: r.files.into_iter().map(|f| (f.name, f.modified_time)).collect(),
                    overwrite_detection: peer.overwrite_detection,
                    total_size: r.total_size,
                    conn_id: peer.conn_id,
                    is_bundle: r.is_bundle,
                })
                .ok();
        }
        Some(file_action::Union::RemoveDir(d)) => {
            fs_tx.send(ipc::FS::RemoveDir { path: d.path, id: d.id, recursive: d.recursive }).ok();
        }
        Some(file_action::Union::RemoveFile(f)) => {
            fs_tx.send(ipc::FS::RemoveFile { path: f.path, id: f.id, file_num: f.file_num }).ok();
        }
        Some(file_action::Union::Create(c)) => {
            fs_tx.send(ipc::FS::CreateDir { path: c.path, id: c.id }).ok();
        }
        Some(file_action::Union::Rename(r)) => {
            fs_tx.send(ipc::FS::Rename { id: r.id, path: r.path, new_name: r.new_name }).ok();
        }
        Some(file_action::Union::Cancel(c)) => {
            fs_tx.send(ipc::FS::CancelWrite { id: c.id }).ok();
            order_tx.send(ReadOrder::Cancel(c.id)).ok();
        }
        Some(file_action::Union::SendConfirm(r)) => {
            order_tx.send(ReadOrder::Confirm(r)).ok();
        }
        _ => {}
    }
}

fn is_a_block(response: &FileResponse) -> bool {
    matches!(response.union, Some(file_response::Union::Block(_)))
}

fn write_order(response: FileResponse, backlog: &AtomicUsize) -> Option<ipc::FS> {
    match response.union? {
        file_response::Union::Block(block) => {
            backlog.fetch_add(block.data.len(), Ordering::SeqCst);
            Some(ipc::FS::WriteBlock {
                id: block.id,
                file_num: block.file_num,
                data: block.data,
                compressed: block.compressed,
            })
        }
        file_response::Union::Done(d) => Some(ipc::FS::WriteDone { id: d.id, file_num: d.file_num }),
        file_response::Union::Digest(d) => Some(ipc::FS::CheckDigest {
            id: d.id,
            file_num: d.file_num,
            file_size: d.file_size,
            last_modified: d.last_modified,
            is_upload: true,
            is_resume: d.is_resume,
        }),
        file_response::Union::Error(e) => Some(ipc::FS::WriteError {
            id: e.id,
            file_num: e.file_num,
            err: e.error,
        }),
        _ => None,
    }
}

async fn run_read_jobs(
    mut orders: mpsc::UnboundedReceiver<ReadOrder>,
    jobs_end: tokio::io::DuplexStream,
    fs_tx: mpsc::UnboundedSender<ipc::FS>,
) {
    let mut stream = hbb_common::Stream::from(jobs_end, no_address());
    let mut jobs: Vec<TransferJob> = Vec::new();
    loop {
        if jobs.is_empty() {
            match orders.recv().await {
                Some(order) => take_order(order, &mut jobs, &fs_tx).await,
                None => return,
            }
            continue;
        }
        loop {
            match orders.try_recv() {
                Ok(order) => take_order(order, &mut jobs, &fs_tx).await,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => return,
            }
        }
        if fs::handle_read_jobs(&mut jobs, &mut stream, true).await.is_err() {
            return;
        }
        sleep(READ_JOB_PAUSE).await;
    }
}

async fn take_order(order: ReadOrder, jobs: &mut Vec<TransferJob>, fs_tx: &mpsc::UnboundedSender<ipc::FS>) {
    match order {
        ReadOrder::New(job) => jobs.push(job),
        ReadOrder::Cancel(id) => {
            fs::remove_job(id, jobs);
        }
        ReadOrder::Confirm(request) => match fs::get_job(request.id, jobs) {
            Some(job) => {
                job.confirm(&request).await;
            }
            None => {
                if let Ok(bytes) = request.write_to_bytes() {
                    fs_tx.send(ipc::FS::SendConfirm(bytes)).ok();
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(set: impl FnOnce(&mut FileAction)) -> Message {
        let mut action = FileAction::new();
        set(&mut action);
        let mut msg = Message::new();
        msg.set_file_action(action);
        msg
    }

    #[test]
    fn the_user_side_may_only_answer_with_file_replies() {
        let mut reply = Message::new();
        reply.set_file_response(FileResponse::new());
        assert!(user_may_send(&reply));
        assert!(user_may_send(&action(|a| a.set_send_confirm(FileTransferSendConfirmRequest::new()))));
        let mut action_msg = Message::new();
        action_msg.set_file_action(FileAction::new());
        let read_dir = action(|a| a.set_read_dir(ReadDir::new()));
        let remove = action(|a| a.set_remove_file(FileRemoveFile::new()));
        let send = action(|a| a.set_send(FileTransferSendRequest::new()));
        let receive = action(|a| a.set_receive(FileTransferReceiveRequest::new()));
        let mut login = Message::new();
        login.set_login_response(LoginResponse::new());
        let mut box_msg = Message::new();
        box_msg.set_message_box(MessageBox::new());
        let mut clipboard = Message::new();
        clipboard.set_clipboard(Clipboard::new());
        for msg in [action_msg, read_dir, remove, send, receive, login, box_msg, clipboard, Message::new()] {
            assert!(!user_may_send(&msg));
        }
    }

    #[test]
    fn the_viewer_may_send_file_work_but_no_printer_job() {
        let generic = action(|a| {
            a.set_send(FileTransferSendRequest {
                file_type: file_transfer_send_request::FileType::Generic.into(),
                ..Default::default()
            })
        });
        let printer = action(|a| {
            a.set_send(FileTransferSendRequest {
                file_type: file_transfer_send_request::FileType::Printer.into(),
                ..Default::default()
            })
        });
        assert!(viewer_may_send(&generic));
        assert!(!viewer_may_send(&printer));
        assert!(viewer_may_send(&action(|a| a.set_read_dir(ReadDir::new()))));
        assert!(!viewer_may_send(&action(|_| {})));
        let mut block = Message::new();
        block.set_file_response(FileResponse::new());
        assert!(viewer_may_send(&block));
        let mut key = Message::new();
        key.set_key_event(KeyEvent::new());
        assert!(!viewer_may_send(&key));
    }

    #[test]
    fn the_first_listing_asks_the_user_side() {
        let msg = read_dir_message("/Users/example", true);
        let Some(message::Union::FileAction(a)) = msg.union else {
            panic!("not a file action");
        };
        let Some(file_action::Union::ReadDir(rd)) = a.union else {
            panic!("not a listing");
        };
        assert_eq!(rd.path, "/Users/example");
        assert!(rd.include_hidden);
    }

    #[test]
    fn a_download_is_logged_from_its_listing() {
        let msg = fs::new_dir2(7, "/Users/example/a".to_owned(), vec![FileEntry { name: "b.txt".to_owned(), size: 3, ..Default::default() }], false);
        assert_eq!(listed_download(&msg), Some((7, vec![("b.txt".to_owned(), 3)])));
        let mut other = Message::new();
        other.set_file_response(FileResponse::new());
        assert_eq!(listed_download(&other), None);
    }

    #[test]
    fn an_upload_block_counts_until_it_is_written() {
        let backlog = AtomicUsize::new(0);
        let mut response = FileResponse::new();
        response.set_block(FileTransferBlock {
            id: 1,
            data: vec![0u8; 10].into(),
            ..Default::default()
        });
        assert!(matches!(write_order(response, &backlog), Some(ipc::FS::WriteBlock { .. })));
        assert_eq!(backlog.load(Ordering::SeqCst), 10);
        let mut digest = FileResponse::new();
        digest.set_digest(FileTransferDigest::new());
        assert!(matches!(
            write_order(digest, &backlog),
            Some(ipc::FS::CheckDigest { is_upload: true, .. })
        ));
        assert!(write_order(FileResponse::new(), &backlog).is_none());
    }
}
