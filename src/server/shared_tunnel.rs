use super::user_link;
use crate::{
    ipc::{self, Data, DataSessionAgent},
    shared_mac::LinkKind,
};
use hbb_common::{
    libc, log,
    tokio::{
        net::TcpStream,
        task::spawn_blocking,
        time::{timeout, Duration},
    },
};
use std::{
    io::{Error, ErrorKind, Result},
    os::unix::io::{FromRawFd, OwnedFd, RawFd},
};

const MAX_DIALS: usize = 8;
const READY_LINKS: usize = 4;
const DIAL_TIMEOUT: Duration = Duration::from_millis(2_500);
const ANSWER_MS: i32 = 5_000;
const SEND_MS: i32 = 1_000;
const DIALED: u8 = 1;
const NOT_DIALED: u8 = 0;
const CONTROL_WORDS: usize = 8;

pub async fn dial(uid: u32, address: &str) -> Result<TcpStream> {
    let (owner, mut conn) = user_link::claim_link(0, LinkKind::Tunnel)
        .await
        .map_err(|reason| Error::new(ErrorKind::NotConnected, reason))?;
    if owner != uid {
        return Err(Error::new(ErrorKind::PermissionDenied, "another person is at the console now"));
    }
    let asked = Data::SessionAgent(DataSessionAgent::Dial { conn_id: 0, address: address.to_owned() });
    conn.send(&asked)
        .await
        .map_err(|e| Error::new(ErrorKind::BrokenPipe, e.to_string()))?;
    let socket = spawn_blocking(move || receive_socket(conn.raw_fd(), ANSWER_MS))
        .await
        .map_err(|e| Error::new(ErrorKind::Other, e.to_string()))
        .and_then(|received| received)
        .map_err(|e| {
            log::info!("A tunnel for user {} could not reach {}: {}", uid, address, e);
            e
        })?;
    let socket = std::net::TcpStream::from(socket);
    socket.peer_addr()?;
    socket.set_nonblocking(true)?;
    TcpStream::from_std(socket)
}

pub fn start_user_side(uid: u32) {
    std::thread::spawn(move || {
        user_link::run_user_side(
            uid,
            "Tunnel",
            1,
            user_link::offer(
                uid,
                "a tunnel",
                |sid| Data::SessionAgent(DataSessionAgent::TunnelHello { sid }),
                |asked| match asked {
                    Data::SessionAgent(DataSessionAgent::Dial { conn_id, address }) => Some((conn_id, address)),
                    _ => None,
                },
                None,
                MAX_DIALS,
                READY_LINKS,
                |conn, _, address: String| dial_for_root(conn, address),
            ),
        )
    });
}

async fn dial_for_root(conn: ipc::CaptureHost, address: String) {
    let socket = match timeout(DIAL_TIMEOUT, TcpStream::connect(&address)).await {
        Ok(Ok(socket)) => {
            log::info!("A tunnel reached {} as this user", address);
            Some(socket)
        }
        Ok(Err(e)) => {
            log::info!("A tunnel could not reach its target: {}", e);
            None
        }
        Err(_) => {
            log::info!("A tunnel could not reach its target in time");
            None
        }
    };
    let sent = spawn_blocking(move || {
        let passed = socket.as_ref().map(std::os::unix::io::AsRawFd::as_raw_fd);
        hand_over(conn.raw_fd(), passed)
    })
    .await;
    if !matches!(sent, Ok(Ok(()))) {
        log::warn!("A tunnel socket did not reach the root service");
    }
}

#[repr(C)]
struct Control([u64; CONTROL_WORDS]);

fn wait_for(fd: RawFd, events: libc::c_short, wait_ms: i32) -> Result<()> {
    let mut pollfd = libc::pollfd { fd, events, revents: 0 };
    match unsafe { libc::poll(&mut pollfd, 1, wait_ms) } {
        n if n > 0 => Ok(()),
        0 => Err(Error::new(ErrorKind::TimedOut, "no answer")),
        _ => Err(Error::last_os_error()),
    }
}

fn hand_over(fd: RawFd, socket: Option<RawFd>) -> Result<()> {
    send_answer(fd, socket)?;
    if socket.is_some() {
        wait_for(fd, libc::POLLIN, ANSWER_MS).ok();
    }
    Ok(())
}

fn send_answer(fd: RawFd, socket: Option<RawFd>) -> Result<()> {
    let mut byte = [if socket.is_some() { DIALED } else { NOT_DIALED }];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr() as *mut libc::c_void,
        iov_len: 1,
    };
    let mut control = Control([0; CONTROL_WORDS]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    if let Some(socket) = socket {
        let int_size = std::mem::size_of::<libc::c_int>() as u32;
        msg.msg_control = control.0.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(int_size) } as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            if cmsg.is_null() {
                return Err(Error::new(ErrorKind::Other, "no room for the socket"));
            }
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(int_size) as _;
            std::ptr::copy_nonoverlapping(
                &socket as *const RawFd as *const u8,
                libc::CMSG_DATA(cmsg),
                int_size as usize,
            );
        }
    }
    wait_for(fd, libc::POLLOUT, SEND_MS)?;
    match unsafe { libc::sendmsg(fd, &msg, 0) } {
        1 => Ok(()),
        n if n < 0 => Err(Error::last_os_error()),
        _ => Err(Error::new(ErrorKind::WriteZero, "the answer was not sent")),
    }
}

fn receive_socket(fd: RawFd, wait_ms: i32) -> Result<OwnedFd> {
    wait_for(fd, libc::POLLIN, wait_ms)?;
    let mut byte = [NOT_DIALED];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr() as *mut libc::c_void,
        iov_len: 1,
    };
    let mut control = Control([0; CONTROL_WORDS]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = std::mem::size_of::<Control>() as _;
    let read = unsafe { libc::recvmsg(fd, &mut msg, 0) };
    if read < 0 {
        return Err(Error::last_os_error());
    }
    if msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0 {
        return Err(Error::new(ErrorKind::InvalidData, "the answer was cut short"));
    }
    let received = unsafe { sockets_in(&msg) }.into_iter().next();
    if read != 1 || byte[0] != DIALED {
        return Err(Error::new(ErrorKind::ConnectionRefused, "the target could not be reached"));
    }
    let socket = received.ok_or_else(|| Error::new(ErrorKind::InvalidData, "no socket came with the answer"))?;
    unsafe { libc::fcntl(std::os::unix::io::AsRawFd::as_raw_fd(&socket), libc::F_SETFD, libc::FD_CLOEXEC) };
    Ok(socket)
}

unsafe fn sockets_in(msg: &libc::msghdr) -> Vec<OwnedFd> {
    let mut found = Vec::new();
    let int_size = std::mem::size_of::<libc::c_int>();
    let buffer_end = (msg.msg_control as usize).saturating_add(msg.msg_controllen as usize);
    let mut cmsg = libc::CMSG_FIRSTHDR(msg);
    while !cmsg.is_null() {
        if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
            let claimed = ((*cmsg).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
            let in_buffer = buffer_end.saturating_sub(libc::CMSG_DATA(cmsg) as usize);
            let payload = claimed.min(in_buffer);
            for index in 0..payload / int_size {
                let mut raw: libc::c_int = -1;
                std::ptr::copy_nonoverlapping(
                    libc::CMSG_DATA(cmsg).add(index * int_size),
                    &mut raw as *mut libc::c_int as *mut u8,
                    int_size,
                );
                if raw >= 0 {
                    found.push(OwnedFd::from_raw_fd(raw));
                }
            }
        }
        cmsg = libc::CMSG_NXTHDR(msg, cmsg);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::{io::AsRawFd, net::UnixStream},
    };

    #[test]
    fn a_dialed_socket_crosses_to_the_other_process() {
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dialed = std::net::TcpStream::connect(target.local_addr().unwrap()).unwrap();
        let (mut served, _) = target.accept().unwrap();
        let (user, root) = UnixStream::pair().unwrap();
        send_answer(user.as_raw_fd(), Some(dialed.as_raw_fd())).unwrap();
        drop(dialed);
        let mut received = std::net::TcpStream::from(receive_socket(root.as_raw_fd(), 1_000).unwrap());
        received.write_all(b"ping").unwrap();
        let mut seen = [0u8; 4];
        served.read_exact(&mut seen).unwrap();
        assert_eq!(&seen, b"ping");
    }

    #[test]
    fn many_sockets_are_closed_and_refused() {
        let (user, root) = UnixStream::pair().unwrap();
        let extra: Vec<std::net::UdpSocket> =
            (0..20).map(|_| std::net::UdpSocket::bind("127.0.0.1:0").unwrap()).collect();
        let fds: Vec<RawFd> = extra.iter().map(|socket| socket.as_raw_fd()).collect();
        let int_size = std::mem::size_of::<libc::c_int>();
        let payload = (fds.len() * int_size) as u32;
        let mut control = vec![0u64; 64];
        let mut byte = [DIALED];
        let mut iov = libc::iovec { iov_base: byte.as_mut_ptr() as *mut libc::c_void, iov_len: 1 };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(payload) } as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, libc::CMSG_DATA(cmsg), payload as usize);
            assert_eq!(libc::sendmsg(user.as_raw_fd(), &msg, 0), 1);
        }
        assert_eq!(receive_socket(root.as_raw_fd(), 1_000).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_handed_over_socket_keeps_what_the_server_sent_first() {
        let rt = hbb_common::tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap().to_string();
            std::thread::spawn(move || {
                for stream in listener.incoming().take(50) {
                    let mut stream = stream.unwrap();
                    std::thread::spawn(move || {
                        stream.write_all(b"SSH-2.0-test\r\n").ok();
                        std::thread::sleep(std::time::Duration::from_secs(3));
                    });
                }
            });
            let mut bad = 0;
            for _ in 0..50 {
                let (user, root) = hbb_common::tokio::net::UnixStream::pair().unwrap();
                let user_conn = crate::ipc::ConnectionTmpl::new(user);
                let root_conn = crate::ipc::ConnectionTmpl::new(root);
                let addr = address.clone();
                let user_side = hbb_common::tokio::spawn(async move {
                    let socket = TcpStream::connect(&addr).await.unwrap();
                    spawn_blocking(move || {
                        let passed = std::os::unix::io::AsRawFd::as_raw_fd(&socket);
                        hand_over(user_conn.raw_fd(), Some(passed))
                    })
                    .await
                    .unwrap()
                    .unwrap();
                });
                let got = spawn_blocking(move || receive_socket(root_conn.raw_fd(), ANSWER_MS)).await.unwrap().unwrap();
                let got = std::net::TcpStream::from(got);
                got.set_nonblocking(true).unwrap();
                let mut got = TcpStream::from_std(got).unwrap();
                user_side.await.unwrap();
                let mut seen = [0u8; 32];
                let n = hbb_common::tokio::time::timeout(Duration::from_secs(2), hbb_common::tokio::io::AsyncReadExt::read(&mut got, &mut seen)).await;
                match n {
                    Ok(Ok(n)) if n > 0 => {}
                    other => { bad += 1; eprintln!("bad: {:?}", other.map(|r| r.map_err(|e| e.to_string()))); }
                }
            }
            assert_eq!(bad, 0);
        });
    }

    #[test]
    fn a_failed_dial_hands_over_nothing() {
        let (user, root) = UnixStream::pair().unwrap();
        send_answer(user.as_raw_fd(), None).unwrap();
        assert_eq!(receive_socket(root.as_raw_fd(), 1_000).unwrap_err().kind(), ErrorKind::ConnectionRefused);
        let (_user, root) = UnixStream::pair().unwrap();
        assert_eq!(receive_socket(root.as_raw_fd(), 50).unwrap_err().kind(), ErrorKind::TimedOut);
    }
}
