use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::{ExpectedPeer, NamedPipeClient, PluginPipeName};
use veyrix_plugin_protocol::{
    ErrorCode, MAX_DEADLINE_AHEAD_MS, PROTOCOL_VERSION, Request, Response, ResponseResult,
    decode_frame, encode_frame,
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn request(id: &str, command: &str, deadline: u64) -> Request {
    Request {
        protocol: PROTOCOL_VERSION,
        request_id: id.into(),
        plugin_id: "official.traffic-monitor".into(),
        command: command.into(),
        deadline_unix_ms: deadline,
        payload: json!({"source": "host-test"}),
    }
}

fn exchange(child: &mut std::process::Child, request: &Request) -> std::io::Result<Response> {
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(&encode_frame(request).unwrap())?;
    stdin.flush()?;
    read_response(child.stdout.as_mut().unwrap())
}

fn read_response(input: &mut impl Read) -> std::io::Result<Response> {
    let mut header = [0u8; 4];
    input.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    let mut frame = vec![0; 4 + length];
    frame[..4].copy_from_slice(&header);
    input.read_exact(&mut frame[4..])?;
    let (response, consumed) = decode_frame(&frame)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    assert_eq!(consumed, frame.len());
    Ok(response)
}

#[test]
fn worker_process_round_trips_commands_and_stable_errors() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plugin-worker-spike"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let valid = request("request-1", "traffic.snapshot", now() + 5_000);
    let response = exchange(&mut child, &valid).unwrap();
    assert_eq!(response.request_id, "request-1");
    match response.result {
        ResponseResult::Ok(body) => {
            assert_eq!(body["protocol"], PROTOCOL_VERSION);
            assert_eq!(body["received"]["source"], "host-test");
        }
        ResponseResult::Err(error) => panic!("unexpected error: {error:?}"),
    }

    let unknown = request("request-2", "traffic.unknown", now() + 5_000);
    let response = exchange(&mut child, &unknown).unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Err(error)
            if error.code == ErrorCode::UnknownCommand
    ));

    let expired = request("request-3", "traffic.snapshot", now() - 1);
    let response = exchange(&mut child, &expired).unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Err(error)
            if error.code == ErrorCode::DeadlineExceeded
    ));

    let too_far = request(
        "request-4",
        "traffic.snapshot",
        now() + MAX_DEADLINE_AHEAD_MS + 1_000,
    );
    let response = exchange(&mut child, &too_far).unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Err(error)
            if error.code == ErrorCode::InvalidRequest
    ));

    let mut mismatch = request("request-5", "traffic.snapshot", now() + 5_000);
    mismatch.plugin_id = "official.other-plugin".into();
    let response = exchange(&mut child, &mismatch).unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Err(error)
            if error.code == ErrorCode::PluginMismatch
    ));

    let mut unsupported = request("request-6", "traffic.snapshot", now() + 5_000);
    unsupported.protocol = PROTOCOL_VERSION + 1;
    let response = exchange(&mut child, &unsupported).unwrap();
    assert!(matches!(
        response.result,
        ResponseResult::Err(error)
            if error.code == ErrorCode::UnsupportedVersion
    ));

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn worker_rejects_a_truncated_frame_header() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plugin-worker-spike"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    child.stdin.as_mut().unwrap().write_all(&[0, 0]).unwrap();
    drop(child.stdin.take());

    assert!(!child.wait().unwrap().success());
}

#[test]
fn worker_continues_after_the_launching_host_exits() {
    let root = temp_directory();
    fs::create_dir_all(&root).unwrap();
    let heartbeat = root.join("heartbeat.txt");
    let pid = root.join("worker.pid");
    let stop = root.join("stop");

    let status = Command::new(env!("CARGO_BIN_EXE_plugin-host-exit-spike"))
        .arg(env!("CARGO_BIN_EXE_plugin-worker-spike"))
        .arg(&heartbeat)
        .arg(&pid)
        .arg(&stop)
        .status()
        .unwrap();
    assert!(status.success());

    let first = wait_for_text(&heartbeat, Duration::from_secs(3)).unwrap();
    let first_sequence = first.split_whitespace().nth(1).unwrap().to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        let next = fs::read_to_string(&heartbeat).unwrap_or_default();
        if next
            .split_whitespace()
            .nth(1)
            .is_some_and(|sequence| sequence != first_sequence)
        {
            fs::write(&stop, b"stop").unwrap();
            let exited = wait_for_text(&stop.with_extension("exited"), Duration::from_secs(3));
            assert!(exited.is_ok(), "detached worker did not acknowledge stop");
            let _ = fs::remove_dir_all(&root);
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_dir_all(&root);
    panic!("detached worker heartbeat did not advance after host exit");
}

#[test]
fn named_pipe_worker_serves_successive_host_connections() {
    let nonce_source = now().to_be_bytes();
    let mut nonce = [0u8; 16];
    nonce[8..].copy_from_slice(&nonce_source);
    let nonce_hex = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let host_image = std::env::current_exe().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_plugin-worker-spike"))
        .arg("--ipc")
        .arg("official.traffic-monitor")
        .arg(&nonce_hex)
        .arg(&host_image)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let name = PluginPipeName::new("official.traffic-monitor", nonce).unwrap();

    for attempt in 1..=2 {
        let worker_image = PathBuf::from(env!("CARGO_BIN_EXE_plugin-worker-spike"));
        let expected_worker = ExpectedPeer::new(child.id(), worker_image).unwrap();
        let client = NamedPipeClient::connect_verified(
            &name,
            &expected_worker,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_or_else(|error| panic!("host connection {attempt} failed: {error}"));
        let request = request(
            &format!("pipe-request-{attempt}"),
            "traffic.snapshot",
            now() + 5_000,
        );
        client.write_request(&request).unwrap();
        let response = client
            .read_response_for(&request, Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(response.request_id, format!("pipe-request-{attempt}"));
        assert!(matches!(response.result, ResponseResult::Ok(_)));
        drop(client);
    }

    child.kill().unwrap();
    let _ = child.wait();
}

fn temp_directory() -> PathBuf {
    std::env::temp_dir().join(format!(
        "veyrix-plugin-worker-{}-{}",
        std::process::id(),
        now()
    ))
}

fn wait_for_text(path: &std::path::Path, timeout: Duration) -> std::io::Result<String> {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return Ok(text);
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("{} was not written", path.display()),
    ))
}
