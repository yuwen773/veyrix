use std::io::{self, Read};

use anyhow::Result;
use veyrix_proto::{
    HISTORY_PIPE, HistoryError, HistoryRequest, HistoryResponse, MAX_HISTORY_REQUEST_BYTES,
};

use crate::history::Reader;
use crate::service_pipe::{Server, TIMEOUT};

pub fn start(reader: Reader) -> Result<Server> {
    start_at(HISTORY_PIPE, reader)
}

fn start_at(name: &str, reader: Reader) -> Result<Server> {
    Server::start(name, "veyrix-history-ipc", move |bytes, _stop| {
        let response = match serde_json::from_slice(bytes) {
            Ok(request) => reader.query(request),
            Err(_) => HistoryResponse::Error {
                code: HistoryError::InvalidRequest,
            },
        };
        Ok(serde_json::to_vec(&response)?)
    })
}

pub fn cli_request() -> Result<()> {
    let mut data = Vec::new();
    io::stdin()
        .take((MAX_HISTORY_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    let response = if data.len() <= MAX_HISTORY_REQUEST_BYTES {
        match serde_json::from_slice(&data) {
            Ok(request) => query(&request).unwrap_or(HistoryResponse::Error {
                code: HistoryError::Unavailable,
            }),
            Err(_) => HistoryResponse::Error {
                code: HistoryError::InvalidRequest,
            },
        }
    } else {
        HistoryResponse::Error {
            code: HistoryError::InvalidRequest,
        }
    };
    println!("{}", serde_json::to_string(&response)?);
    Ok(())
}

fn query(request: &HistoryRequest) -> Result<HistoryResponse> {
    let bytes = serde_json::to_vec(request)?;
    let reply = crate::service_pipe::exchange(HISTORY_PIPE, &bytes, TIMEOUT)?;
    Ok(serde_json::from_slice(&reply)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::History;
    use crate::service_pipe::{POLL_INTERVAL, open_client, read_message, write_message};
    use crate::store::Store;
    use std::os::windows::io::AsRawHandle;
    use std::thread;
    use std::time::Instant;
    use veyrix_proto::{HISTORY_VERSION, HistoryQuery, HistoryRange};
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

    #[test]
    fn local_pipe_connects_with_precise_access_and_replies_to_one_query() {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let id = u128::from_be_bytes(random);
        let path = std::env::temp_dir().join(format!("veyrix-history-pipe-{id:032x}"));
        let store = Store::at(path);
        store.ensure_dirs().unwrap();
        let (writer_tx, reader, writer) = History::start(store.clone()).unwrap();
        let name = format!("{HISTORY_PIPE}.Test.{id:032x}");
        let server = start_at(&name, reader).unwrap();
        let pipe = open_client(&name).unwrap();
        let raw = pipe.as_raw_handle();
        let mut pid = 0;
        assert_ne!(unsafe { GetNamedPipeServerProcessId(raw, &mut pid) }, 0);
        assert_eq!(pid, std::process::id());
        let request = HistoryRequest {
            version: HISTORY_VERSION + 1,
            query: HistoryQuery::Overview {
                range: HistoryRange::Today,
            },
        };
        write_message(raw, &serde_json::to_vec(&request).unwrap()).unwrap();
        let mut buffer = [0u8; 1024];
        let deadline = Instant::now() + TIMEOUT;
        let response = loop {
            if let Some(bytes) = read_message(raw, &mut buffer).unwrap() {
                break serde_json::from_slice::<HistoryResponse>(bytes).unwrap();
            }
            assert!(Instant::now() < deadline, "history pipe timed out");
            thread::sleep(POLL_INTERVAL);
        };
        assert_eq!(
            response,
            HistoryResponse::Error {
                code: HistoryError::UnsupportedVersion
            }
        );
        drop(pipe);
        server.stop();
        drop(writer_tx);
        writer.join();
        std::fs::remove_dir_all(store.root()).unwrap();
    }
}
