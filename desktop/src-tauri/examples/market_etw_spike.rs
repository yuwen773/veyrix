//! Read-only provider consumer for the Phase 1 isolated Windows experiment.

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{env, io, ptr::null, sync::mpsc, thread, time::Duration};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_RECORD, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, ProcessTrace, StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::core::GUID;

const PROVIDER: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
const EVENTS: [u16; 10] = [10, 11, 14, 26, 27, 30, 42, 43, 58, 59];

#[repr(C)]
struct Properties {
    trace: EVENT_TRACE_PROPERTIES,
    name_buffer: [u16; 96],
}

impl Properties {
    fn new() -> Self {
        // This Win32 structure uses only integer, union and raw-pointer fields.
        let mut value: Self = unsafe { std::mem::zeroed() };
        value.trace.Wnode.BufferSize = size_of::<Self>() as u32;
        value.trace.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        value.trace.Wnode.ClientContext = 1;
        value.trace.LoggerNameOffset = std::mem::offset_of!(Self, name_buffer) as u32;
        value.trace.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        value.trace.BufferSize = 64;
        value.trace.MinimumBuffers = 4;
        value.trace.MaximumBuffers = 64;
        value.trace.FlushTimer = 1;
        value
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Counter {
    events: u64,
    bytes: u64,
}

struct Probe {
    pids: Vec<u32>,
    totals: Vec<[Counter; EVENTS.len()]>,
    provider_events: u64,
    unreadable_records: u64,
    unmatched_records: u64,
}

impl Probe {
    fn new(pids: Vec<u32>) -> Self {
        Self {
            totals: vec![[Counter::default(); EVENTS.len()]; pids.len()],
            pids,
            provider_events: 0,
            unreadable_records: 0,
            unmatched_records: 0,
        }
    }
}

unsafe extern "system" fn record(data: *mut EVENT_RECORD) {
    // ProcessTrace calls this on its consumer thread. The two pointers are
    // borrowed only during this callback and the context stays live until it returns.
    let event = unsafe { &*data };
    let provider = event.EventHeader.ProviderId;
    if (
        provider.data1,
        provider.data2,
        provider.data3,
        provider.data4,
    ) != (
        PROVIDER.data1,
        PROVIDER.data2,
        PROVIDER.data3,
        PROVIDER.data4,
    ) {
        return;
    }
    let descriptor = event.EventHeader.EventDescriptor;
    let Some(index) = EVENTS.iter().position(|id| *id == descriptor.Id) else {
        return;
    };
    let probe = unsafe { &mut *event.UserContext.cast::<Probe>() };
    probe.provider_events += 1;
    if descriptor.Version != 0 || event.UserDataLength < 8 || event.UserData.is_null() {
        probe.unreadable_records += 1;
        return;
    }
    // These version-0 manifest events start with PID and size (two UInt32s).
    // ETW does not guarantee alignment of the user payload.
    let fields = event.UserData.cast::<u32>();
    let pid = u32::from_le(unsafe { fields.read_unaligned() });
    let size = u32::from_le(unsafe { fields.add(1).read_unaligned() });
    let Some(slot) = probe.pids.iter().position(|candidate| *candidate == pid) else {
        probe.unmatched_records += 1;
        return;
    };
    probe.totals[slot][index].events += 1;
    probe.totals[slot][index].bytes += u64::from(size);
}

fn status(operation: &str, code: u32) -> Result<()> {
    if code != 0 {
        bail!("{operation} returned Win32 error {code}");
    }
    Ok(())
}

struct Loss {
    events: u32,
    buffers: u32,
}

fn stop(handle: CONTROLTRACE_HANDLE) -> Result<Loss> {
    let mut properties = Properties::new();
    // The handle is ours and the output buffer includes room for the session name.
    status("ControlTraceW(STOP)", unsafe {
        ControlTraceW(
            handle,
            null(),
            &raw mut properties.trace,
            EVENT_TRACE_CONTROL_STOP,
        )
    })?;
    Ok(Loss {
        events: properties.trace.EventsLost,
        buffers: properties.trace.RealTimeBuffersLost,
    })
}

fn capture(name: &mut [u16], duration: Duration, probe: &mut Probe) -> Result<Loss> {
    let mut properties = Properties::new();
    let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
    // StartTrace uses a terminated session name and a sized, aligned buffer.
    status("StartTraceW", unsafe {
        StartTraceW(&mut handle, name.as_ptr(), &raw mut properties.trace)
    })?;

    // Zeroed pointers and numeric fields are the documented defaults for OpenTrace.
    let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    logfile.LoggerName = name.as_mut_ptr();
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(record);
    logfile.Context = (&raw mut *probe).cast();
    let consumer = unsafe { OpenTraceW(&mut logfile) };
    if consumer.Value == u64::MAX {
        let error = io::Error::last_os_error();
        stop(handle).context("cleaning up after OpenTraceW failed")?;
        return Err(error).context("OpenTraceW");
    }
    let enable = status("EnableTraceEx2", unsafe {
        EnableTraceEx2(
            handle,
            &PROVIDER,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            0,
            0,
            0,
            1000,
            null(),
        )
    });
    if let Err(error) = enable {
        unsafe { CloseTrace(consumer) };
        stop(handle).context("cleaning up after EnableTraceEx2 failed")?;
        return Err(error);
    }

    let (done, finished) = mpsc::channel::<()>();
    let (processed, stopped) = thread::scope(|scope| {
        let stopper = scope.spawn(move || {
            let _ = finished.recv_timeout(duration);
            let result = stop(handle);
            if result.is_err() {
                // Closing a real-time consumer unblocks a pending ProcessTrace.
                unsafe { CloseTrace(consumer) };
            }
            result
        });
        // The consumer and context stay valid until ProcessTrace has stopped.
        let processed = unsafe { ProcessTrace(&consumer, 1, null(), null()) };
        drop(done);
        (processed, stopper.join().expect("ETW stop thread"))
    });
    let result = stopped?;
    status("CloseTrace", unsafe { CloseTrace(consumer) })?;
    status("ProcessTrace", processed)?;
    Ok(result)
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let seconds: u64 = args
        .next()
        .context("用法 market_etw_spike <秒数 1–60> <受控进程 PID> [其他 PID]")?
        .parse()?;
    let pids = args
        .map(|value| value.parse::<u32>())
        .collect::<Result<Vec<_>, _>>()?;
    ensure!((1..=60).contains(&seconds), "采集时长须为 1–60 秒");
    ensure!(
        (1..=8).contains(&pids.len()) && pids.iter().all(|pid| *pid != 0),
        "输入 1–8 个受控进程 PID"
    );
    ensure!(
        pids.iter()
            .enumerate()
            .all(|(i, pid)| !pids[..i].contains(pid)),
        "PID 重复"
    );
    let mut probe = Probe::new(pids);
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(|err| anyhow::anyhow!("ETW session nonce: {err}"))?;
    let session = format!("VeyrixMarketEtwSpike-{:016x}", u64::from_le_bytes(nonce));
    let mut name = session.encode_utf16().chain([0]).collect::<Vec<_>>();
    eprintln!("ETW session {session}; collection window {seconds}s");
    let returned = capture(&mut name, Duration::from_secs(seconds), &mut probe)?;
    println!(
        "{}",
        serde_json::json!({
            "event_ids": EVENTS,
            "watched_slots": probe.totals,
            "provider_events": probe.provider_events,
            "unreadable_records": probe.unreadable_records,
            "unmatched_records": probe.unmatched_records,
            "events_lost": returned.events,
            "buffers_lost": returned.buffers,
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_payload_pid_and_keeps_raw_event_types_separate() {
        let mut probe = Probe::new(vec![41, 42]);
        let mut fields = [42u32, 2048];
        // This synthesized ETW record supplies the same lifetime and buffer
        // guarantees as a ProcessTrace invocation.
        let mut event: EVENT_RECORD = unsafe { std::mem::zeroed() };
        event.EventHeader.ProviderId = PROVIDER;
        event.EventHeader.ProcessId = 41;
        event.UserData = fields.as_mut_ptr().cast();
        event.UserDataLength = 8;
        event.UserContext = (&raw mut probe).cast();
        for id in [10, 14, 59] {
            event.EventHeader.EventDescriptor.Id = id;
            unsafe { record(&raw mut event) };
        }
        assert_eq!(probe.provider_events, 3);
        assert!(probe.totals[0].iter().all(|counter| counter.events == 0));
        for index in [0, 2, 9] {
            assert_eq!(probe.totals[1][index].events, 1);
            assert_eq!(probe.totals[1][index].bytes, 2048);
        }
        event.UserDataLength = 4;
        unsafe { record(&raw mut event) };
        event.UserDataLength = 8;
        event.EventHeader.EventDescriptor.Version = 1;
        unsafe { record(&raw mut event) };
        assert_eq!(probe.unreadable_records, 2);
        assert_eq!(probe.totals[1][9].events, 1);
    }
}
