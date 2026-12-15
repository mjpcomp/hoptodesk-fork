use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
};

use crate::client::*;
use crate::tunnel_mux::{Event, LeftoverFrames, Limits, Role, Tunnel, MAX_FRAME_BYTES};
use hbb_common::{
    allow_err, bail,
    config::CONNECT_TIMEOUT,
    futures::{SinkExt, StreamExt},
    log,
    message_proto::*,
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    tcp, timeout,
    tokio::{self, net::TcpStream, sync::mpsc},
    tokio_util::codec::{BytesCodec, Framed},
    ResultType, Stream,
};

static LOGIN_TARGET: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static NEXT_LISTENER: AtomicU64 = AtomicU64::new(1);

lazy_static::lazy_static! {
    static ref LISTEN_RESULTS: Mutex<HashMap<i32, (u64, Result<(), String>)>> = Default::default();
}

pub fn listen_result(port: i32) -> Option<Result<(), String>> {
    LISTEN_RESULTS.lock().unwrap().get(&port).map(|(_, result)| result.clone())
}

pub fn forget_listen_result(port: i32) {
    LISTEN_RESULTS.lock().unwrap().remove(&port);
}

fn note_listen_result(port: i32, result: Result<(), String>) -> u64 {
    let listener_id = NEXT_LISTENER.fetch_add(1, Ordering::Relaxed);
    LISTEN_RESULTS.lock().unwrap().insert(port, (listener_id, result));
    listener_id
}

fn forget_listener(port: i32, listener_id: u64) {
    let mut results = LISTEN_RESULTS.lock().unwrap();
    if results.get(&port).map(|(id, _)| *id) == Some(listener_id) {
        results.remove(&port);
    }
}

enum Login<R> {
    Stopped,
    Forward(Stream, Option<Arc<R>>, bool, LeftoverFrames),
    Streams(Stream, Option<Arc<R>>, Vec<u8>),
}

fn run_rdp(port: u16) {
    std::process::Command::new("cmdkey")
        .arg("/delete:localhost")
        .output()
        .ok();
    let username = std::env::var("rdp_username").unwrap_or_default();
    let password = std::env::var("rdp_password").unwrap_or_default();
    if !username.is_empty() || !password.is_empty() {
        let mut args = vec!["/generic:localhost".to_owned()];
        if !username.is_empty() {
            args.push(format!("/user:{}", username));
        }
        if !password.is_empty() {
            args.push(format!("/pass:{}", password));
        }
        std::process::Command::new("cmdkey")
            .args(&args)
            .output()
            .ok();
    }
    std::process::Command::new("mstsc")
        .arg(format!("/v:localhost:{}", port))
        .spawn()
        .ok();
}

pub async fn listen(
    id: String,
    password: crate::ui_session_interface::PresetPassword,
    port: i32,
    interface: impl Interface,
    ui_receiver: mpsc::UnboundedReceiver<Data>,
    lc: Arc<RwLock<LoginConfigHandler>>,
    remote_host: String,
    remote_port: i32,
) -> ResultType<()> {
    let bound = match tcp::new_listener(format!("127.0.0.1:{}", port), true).await {
        Ok(listener) => listener.local_addr().map(|addr| (listener, addr)).map_err(Into::into),
        Err(err) => Err(err),
    };
    let listener_id = note_listen_result(port, bound.as_ref().map(|_| ()).map_err(|err| err.to_string()));
    let (listener, addr) = bound?;
    log::info!("listening on port {:?}", addr);
    let is_rdp = port == 0;
    if is_rdp {
        run_rdp(addr.port());
    }
    let mut ui_receiver = ui_receiver;
    let target = (remote_host, remote_port);
    let mut tunnel: Option<mpsc::UnboundedSender<(TcpStream, Vec<u8>)>> = None;
    loop {
        tokio::select! {
            Ok((forward, addr)) = listener.accept() => {
                log::info!("new connection from {:?}", addr);
                let forward = match tunnel.take() {
                    Some(streams) => match streams.send((forward, Vec::new())) {
                        Ok(()) => {
                            tunnel = Some(streams);
                            continue;
                        }
                        Err(mpsc::error::SendError((forward, _))) => forward,
                    },
                    None => forward,
                };
                let id = id.clone();
                let password = password.get();
                let mut forward = Framed::new(forward, BytesCodec::new());
                let allow_insecure = lc.read().unwrap().allow_insecure;
                let mut close_port_forward = false;
                match connect_and_login(&id, &password, &mut ui_receiver, interface.clone(), &mut forward, is_rdp, allow_insecure, &mut close_port_forward, &target).await {
                    Ok(Login::Streams(stream, relay, mut early_data)) => {
                        interface.msgbox("info", "port-forward-status", &format!("[port:{}] connected", port), "");
                        let parts = forward.into_parts();
                        early_data.extend_from_slice(&parts.read_buf);
                        let (streams, new_streams) = mpsc::unbounded_channel();
                        streams.send((parts.io, early_data)).ok();
                        tunnel = Some(streams);
                        let interface = interface.clone();
                        tokio::spawn(async move {
                            let _relay = relay;
                            run_tunnel(stream, new_streams, interface, port).await;
                        });
                    }
                    Ok(Login::Forward(stream, relay, framed, leftover)) => {
                        interface.msgbox("info", "port-forward-status", &format!("[port:{}] connected", port), "");
                        let interface = interface.clone();
                        let port = port;
                        tokio::spawn(async move {
                            let _relay = relay;
                            if let Err(err) = run_forward(forward, stream, framed, leftover).await {
                               interface.msgbox("error", "Error", &format!("[port:{}] {}", port, err), "");
                            }
                            log::info!("connection from {:?} closed", addr);
                       });
                    }
                    Err(err) => {
                        interface.msgbox("error", "Error", &format!("[port:{}] {}", port, err), "");
                    }
                    Ok(Login::Stopped) if close_port_forward => {
                        break;
                    }
                    Ok(Login::Stopped) => {}
                }
            }
            d = ui_receiver.recv() => {
                match d {
                    Some(Data::Close) => {
                        break;
                    }
                    Some(Data::NewRDP) => {
                        println!("receive run_rdp from ui_receiver");
                        run_rdp(addr.port());
                    }
                    _ => {}
                }
            }
        }
    }
    forget_listener(port, listener_id);
    Ok(())
}

async fn connect_and_login(
    id: &str,
    password: &str,
    ui_receiver: &mut mpsc::UnboundedReceiver<Data>,
    interface: impl Interface,
    forward: &mut Framed<TcpStream, BytesCodec>,
    is_rdp: bool,
    allow_insecure: bool,
    close_port_forward: &mut bool,
    target: &(String, i32),
) -> ResultType<Login<impl webrtc_util::Conn>> {
    let conn_type = if is_rdp {
        ConnType::RDP
    } else {
        ConnType::PORT_FORWARD
    };
    let (mut stream, relay, .., changed_peer_pk) = Client::start(id, conn_type).await?;
    if !stream.is_secured() && crate::tunnel_mux::updated_only() {
        interface.msgbox("error", "Login Error", crate::tunnel_mux::NOT_SECURE, "");
        return Ok(Login::Stopped);
    }
    if !stream.is_secured() && !allow_insecure {
        interface.msgbox(
            "input-insecure-nocancel-nook-hasyes-hasno",
            "Connection not secure",
            "A secure connection could not be established. Continue anyway?",
            "",
        );
        *close_port_forward = true;
        return Ok(Login::Stopped);
    }
    let interface = interface;
    let mut buffer = Vec::new();
    let streams;
    let framed;
    loop {
        tokio::select! {
            res = timeout(CONNECT_TIMEOUT, stream.next()) => match res {
                Err(_) => {
                    bail!("Timeout");
                }
                Ok(Some(Ok(bytes))) => {
                    let msg_in = Message::parse_from_bytes(&bytes)?;
                    match msg_in.union {
                        Some(message::Union::Hash(hash)) => {
                            if let Some(refusal) = crate::tunnel_mux::refusal(stream.is_secured(), false, hash.tunnel_framed) {
                                interface.msgbox("error", "Login Error", refusal.from_viewer(), "");
                                return Ok(Login::Stopped);
                            }
                            let _login_target = LOGIN_TARGET.lock().await;
                            interface.get_lch().write().unwrap().port_forward = target.clone();
                            interface.handle_hash(password, hash, &mut stream).await;
                        }
                        Some(message::Union::LoginResponse(lr)) => match lr.union {
                            Some(login_response::Union::Error(err)) => {
                                if !interface.handle_login_error(&err) {
                                	return Ok(Login::Stopped);
								}
                            }
                            Some(login_response::Union::PeerInfo(pi)) => {
                                streams = pi.features.tunnel_streams && crate::tunnel_mux::enabled();
                                framed = pi.features.tunnel_framed;
                                if let Some(refusal) = crate::tunnel_mux::refusal(stream.is_secured(), streams, framed) {
                                    interface.msgbox("error", "Login Error", refusal.from_viewer(), "");
                                    return Ok(Login::Stopped);
                                }
                                interface.get_lch().write().unwrap().changed_peer_pk = changed_peer_pk;
                                interface.handle_peer_info(pi);
                                break;
                            }
                            _ => {}
                        }
                        Some(message::Union::TestDelay(t)) => {
                            interface.handle_test_delay(t, &mut stream).await;
                        }
                        _ => {}
                    }
                }
                Ok(Some(Err(err))) => {
                    bail!("Connection closed: {}", err);
                }
                _ => {
                    bail!("Connection lost");
                }
            },
            d = ui_receiver.recv() => {
                match d {
                    Some(Data::Login((os_username, os_password, password, remember))) => {
                        let _login_target = LOGIN_TARGET.lock().await;
                        interface.get_lch().write().unwrap().port_forward = target.clone();
                        interface.handle_login_from_ui(os_username, os_password, password, remember, &mut stream).await;
                    }
                    Some(Data::Message(msg)) => {
                        allow_err!(stream.send(&msg).await);
                    }
                    _ => {}
                }
            },
            res = forward.next() => {
                if let Some(Ok(bytes)) = res {
                    buffer.extend(bytes);
                } else {
                    return Ok(Login::Stopped);
                }
            },
        }
    }
    if streams {
        return Ok(Login::Streams(stream, relay, buffer));
    }
    let leftover = if framed {
        LeftoverFrames::none()
    } else {
        LeftoverFrames::from_stream(&mut stream)
    };
    crate::tunnel_mux::settle(&mut stream, framed);
    if !buffer.is_empty() {
        allow_err!(crate::tunnel_mux::forward_data(&mut stream, buffer.into(), framed).await);
    }
    Ok(Login::Forward(stream, relay, framed, leftover))
}

async fn run_tunnel(
    mut stream: Stream,
    mut new_streams: mpsc::UnboundedReceiver<(TcpStream, Vec<u8>)>,
    interface: impl Interface,
    port: i32,
) {
    log::info!("tunnel on port {} carries its connections as streams", port);
    stream.set_max_packet_length(MAX_FRAME_BYTES);
    let mut tunnel = Tunnel::new(Role::Viewer, Limits::default());
    let mut failed = false;
    let ended = loop {
        tokio::select! {
            new_stream = new_streams.recv() => match new_stream {
                Some((socket, early_data)) => tunnel.open(socket, early_data),
                None => break None,
            },
            event = tunnel.next(&mut stream) => match event {
                Ok(Event::StreamFailed(error)) => {
                    failed = true;
                    interface.msgbox("error", "Login Error", &error, "");
                }
                Ok(Event::StreamOpened) => {
                    if failed {
                        failed = false;
                        interface.msgbox("info", "port-forward-status", &format!("[port:{}] connected", port), "");
                    }
                }
                Err(err) => break Some(err),
            },
        }
    };
    match ended {
        Some(err) => {
            log::info!("tunnel on port {} ended: {}", port, err);
            if tunnel.closed_by_peer() {
                interface.msgbox("error", "Error", &err.to_string(), "");
            } else if tunnel.open_streams() > 0 {
                interface.msgbox("error", "Error", &format!("[port:{}] {}", port, err), "");
            }
        }
        None => {
            let mut misc = Misc::new();
            misc.set_close_reason(String::new());
            let mut goodbye = Message::new();
            goodbye.set_misc(misc);
            timeout(1000, stream.send(&goodbye)).await.ok();
        }
    }
}

async fn run_forward(
    forward: Framed<TcpStream, BytesCodec>,
    stream: Stream,
    framed: bool,
    mut leftover: LeftoverFrames,
) -> ResultType<()> {
    log::info!("new port forwarding connection started, framed: {}", framed);
    let mut forward = forward;
    let mut stream = stream;
    loop {
        tokio::select! {
            res = forward.next() => {
                if let Some(Ok(bytes)) = res {
                    allow_err!(crate::tunnel_mux::forward_data(&mut stream, bytes.into(), framed).await);
                } else {
                    break;
                }
            },
            res = stream.next() => {
                if let Some(Ok(bytes)) = res {
                    let bytes = leftover.strip(bytes);
                    if !bytes.is_empty() {
                        allow_err!(forward.send(bytes).await);
                    }
                } else {
                    break;
                }
            },
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunnel_mux::{forward_data, settle};
    use hbb_common::tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use std::{net::SocketAddr, time::Duration};

    const PATIENCE: Duration = Duration::from_secs(20);

    fn secured_pipe() -> (Stream, Stream) {
        let (viewer_end, host_end) = tokio::io::duplex(1024 * 1024);
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut viewer = Stream::from(viewer_end, addr);
        let mut host = Stream::from(host_end, addr);
        #[cfg(not(feature = "fips"))]
        {
            use hbb_common::sodiumoxide::crypto::secretbox::Key;
            viewer.set_key(Key([1u8; 32]), Key([2u8; 32]));
            host.set_key(Key([2u8; 32]), Key([1u8; 32]));
        }
        (viewer, host)
    }

    fn clipboard_ready() -> Message {
        let mut cliprdr = Cliprdr::new();
        cliprdr.set_ready(CliprdrMonitorReady::new());
        let mut msg = Message::new();
        msg.set_cliprdr(cliprdr);
        msg
    }

    async fn echoes_through_the_viewer(framed: bool) {
        echoes_after_host_messages(framed, 0).await;
    }

    async fn echoes_after_host_messages(framed: bool, late_messages: usize) {
        let (mut viewer, mut host) = secured_pipe();
        for _ in 0..late_messages {
            host.send(&clipboard_ready()).await.unwrap();
        }
        let leftover = if framed {
            LeftoverFrames::none()
        } else {
            LeftoverFrames::from_stream(&mut viewer)
        };
        settle(&mut viewer, framed);
        settle(&mut host, framed);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let forward = Framed::new(socket, BytesCodec::new());
            run_forward(forward, viewer, framed, leftover).await.ok();
        });
        tokio::spawn(async move {
            while let Some(Ok(bytes)) = host.next().await {
                if forward_data(&mut host, bytes.freeze(), framed).await.is_err() {
                    return;
                }
            }
        });
        let payload: Vec<u8> = (0..200_000).map(|n| (n % 251) as u8).collect();
        let mut app = TcpStream::connect(local).await.unwrap();
        let (mut reader, mut writer) = app.split();
        let mut back = vec![0u8; payload.len()];
        let echo = async {
            let (written, read) =
                tokio::join!(writer.write_all(&payload), reader.read_exact(&mut back));
            written.unwrap();
            read.unwrap();
        };
        tokio::time::timeout(PATIENCE, echo)
            .await
            .expect("the echo comes back in time");
        assert!(back == payload, "echo differs from what was sent");
    }

    #[tokio::test]
    async fn a_framed_connection_echoes_through_the_viewer() {
        echoes_through_the_viewer(true).await;
    }

    #[tokio::test]
    async fn a_connection_to_an_older_end_echoes_through_the_viewer() {
        echoes_through_the_viewer(false).await;
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn a_message_an_older_host_sends_after_its_login_reply_stays_out_of_the_data() {
        echoes_after_host_messages(false, 1).await;
    }

    #[cfg(not(feature = "fips"))]
    #[tokio::test]
    async fn two_late_messages_from_an_older_host_stay_out_of_the_data() {
        echoes_after_host_messages(false, 2).await;
    }
}
