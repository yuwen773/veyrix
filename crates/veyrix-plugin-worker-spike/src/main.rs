use serde_json::json;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::{ExpectedPeer, NamedPipeServer, PluginPipeName};
use veyrix_plugin_protocol::{
    ErrorCode, MAX_FRAME_BYTES, PROTOCOL_VERSION, ProtocolError, Request, Response, ResponseResult,
    RpcError, decode_frame, encode_frame,
};

fn main() -> anyhow::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|arg| arg == "--heartbeat") {
        let heartbeat = path_arg(&args, 1)?;
        let stop = path_arg(&args, 2)?;
        return Ok(heartbeat_worker(&heartbeat, &stop)?);
    }
    if args.first().is_some_and(|arg| arg == "--ipc") {
        return ipc_worker(&args[1..]);
    }

    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    loop {
        let frame = match read_frame(&mut input) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        };
        let request = match decode_frame::<Request>(&frame) {
            Ok((request, consumed)) if consumed == frame.len() => request,
            _ => {
                let response = malformed_response();
                write_frame(&mut output, &response)?;
                return Ok(());
            }
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let response = handle_request(&request, now);
        write_frame(&mut output, &response)?;
        output.flush()?;
    }
}

fn ipc_worker(args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.len() == 3,
        "usage: --ipc <plugin-id> <32-hex-nonce> <host-image>"
    );
    let plugin_id = args[0]
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("plugin identifier is not Unicode"))?;
    let nonce = parse_nonce(
        args[1]
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("IPC nonce is not Unicode"))?,
    )?;
    let name = PluginPipeName::new(plugin_id, nonce)?;
    let expected = ExpectedPeer::for_image(PathBuf::from(&args[2]))?;

    loop {
        let server = NamedPipeServer::create(&name)?;
        let peer = accept_connection(&server, &expected)?;
        eprintln!(
            "plugin worker accepted pid={} image={}",
            peer.process_id,
            peer.image.display()
        );

        loop {
            let deadline = Instant::now() + Duration::from_secs(60);
            let Ok(request) = server.read_request(deadline) else {
                break;
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if server
                .write_response(&handle_request(&request, now))
                .is_err()
            {
                break;
            }
        }
    }
}

fn accept_connection(
    server: &NamedPipeServer,
    expected: &ExpectedPeer,
) -> anyhow::Result<veyrix_plugin_ipc::VerifiedPeer> {
    loop {
        let deadline = Instant::now() + Duration::from_secs(30);
        match server.accept(expected, deadline) {
            Ok(peer) => return Ok(peer),
            Err(error) if error.to_string().contains("accept deadline expired") => {}
            Err(error) => return Err(error),
        }
    }
}

fn parse_nonce(value: &str) -> anyhow::Result<[u8; 16]> {
    anyhow::ensure!(
        value.len() == 32 && value.is_ascii(),
        "IPC nonce must contain 32 hexadecimal characters"
    );
    let mut nonce = [0u8; 16];
    for (index, byte) in nonce.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)?;
    }
    Ok(nonce)
}

fn handle_request(request: &Request, now: u64) -> Response {
    match request.validate("official.traffic-monitor", now) {
        Ok(()) if request.command == "traffic.snapshot" => Response::ok(
            request,
            json!({
                "workerPid": std::process::id(),
                "protocol": PROTOCOL_VERSION,
                "received": request.payload,
            }),
        ),
        Ok(()) => Response::error(request, ErrorCode::UnknownCommand, "unknown command"),
        Err(ProtocolError::DeadlineExceeded) => {
            Response::error(request, ErrorCode::DeadlineExceeded, "deadline exceeded")
        }
        Err(error @ ProtocolError::PluginMismatch) => {
            Response::error(request, ErrorCode::PluginMismatch, error.to_string())
        }
        Err(error @ ProtocolError::UnsupportedVersion) => {
            Response::error(request, ErrorCode::UnsupportedVersion, error.to_string())
        }
        Err(error) => Response::error(request, ErrorCode::InvalidRequest, error.to_string()),
    }
}

fn path_arg(args: &[std::ffi::OsString], index: usize) -> io::Result<PathBuf> {
    args.get(index)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing heartbeat path"))
}

fn heartbeat_worker(heartbeat: &Path, stop: &Path) -> io::Result<()> {
    let started = SystemTime::now();
    for sequence in 0..300 {
        if stop.exists() {
            fs::write(
                stop.with_extension("exited"),
                format!("{}\n", std::process::id()),
            )?;
            return Ok(());
        }
        let elapsed = started.elapsed().unwrap_or_default().as_millis();
        fs::write(
            heartbeat,
            format!("{} {} {}\n", std::process::id(), sequence, elapsed),
        )?;
        thread::sleep(Duration::from_millis(50));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "heartbeat worker was not stopped",
    ))
}

fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut header_bytes = 0;
    while header_bytes < header.len() {
        match input.read(&mut header[header_bytes..]) {
            Ok(0) if header_bytes == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete frame header",
                ));
            }
            Ok(read) => header_bytes += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_be_bytes(header) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame exceeds protocol limit",
        ));
    }
    let mut frame = Vec::with_capacity(4 + length);
    frame.extend_from_slice(&header);
    frame.resize(4 + length, 0);
    input.read_exact(&mut frame[4..])?;
    Ok(Some(frame))
}

fn write_frame(output: &mut impl Write, response: &Response) -> io::Result<()> {
    let frame = encode_frame(response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    output.write_all(&frame)
}

fn malformed_response() -> Response {
    Response {
        protocol: PROTOCOL_VERSION,
        request_id: "unidentified".into(),
        plugin_id: "official.traffic-monitor".into(),
        result: ResponseResult::Err(RpcError {
            code: ErrorCode::InvalidRequest,
            message: "malformed request frame".into(),
        }),
    }
}
