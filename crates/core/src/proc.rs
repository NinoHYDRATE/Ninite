//! Process spawning: argument arrays only (never a shell, spec §5),
//! `CREATE_NO_WINDOW`, UTF-8 output, and a Windows Job Object so cancel
//! kills the whole tree including FFmpeg children (spec §5 "Process
//! control"). Closing the handle/joining the job kills children, so the
//! app cannot leave orphans behind.

use crate::error::DlError;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<String>,
    pub stderr: String,
    pub cancelled: bool,
}

// ----- Windows Job Object via direct FFI (kernel32) -----------------------

#[cfg(windows)]
mod job {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;
    pub type Bool = i32;
    pub type Dword = u32;

    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: Dword = 9;
    const PROCESS_SET_QUOTA: Dword = 0x0100;
    const PROCESS_TERMINATE: Dword = 0x0001;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            info_class: Dword,
            info: *const c_void,
            info_len: Dword,
        ) -> Bool;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> Bool;
        fn OpenProcess(access: Dword, inherit: Bool, pid: Dword) -> Handle;
        fn CloseHandle(handle: Handle) -> Bool;
    }

    /// RAII job handle: dropping it closes the job, which (with
    /// KILL_ON_JOB_CLOSE) terminates every process in it.
    pub struct Job(Handle);

    // The handle is only ever closed (on drop/take) and never dereferenced;
    // moving it between threads is safe.
    unsafe impl Send for Job {}

    impl Job {
        #[allow(clippy::too_many_lines)]
        pub fn assign(pid: u32) -> Option<Job> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info = ExtendedLimitInformation::default();
                info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as Dword,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return None;
                }
                let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if proc_handle.is_null() {
                    CloseHandle(job);
                    return None;
                }
                let assigned = AssignProcessToJobObject(job, proc_handle);
                CloseHandle(proc_handle);
                if assigned == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Job(job))
            }
        }

    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Job handle kept alive for the child's lifetime (Windows); no-op stub
/// elsewhere — the app only ships on Windows (spec §1).
pub struct ManagedJob {
    #[cfg(windows)]
    inner: std::sync::Mutex<Option<job::Job>>,
}

impl ManagedJob {
    pub fn assign(pid: u32) -> ManagedJob {
        #[cfg(windows)]
        {
            ManagedJob { inner: std::sync::Mutex::new(job::Job::assign(pid)) }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            ManagedJob {}
        }
    }

    pub fn kill(&self) {
        // Taking the Job out closes its handle on drop, which triggers
        // KILL_ON_JOB_CLOSE for the whole tree.
        #[cfg(windows)]
        if let Ok(mut g) = self.inner.lock() {
            drop(g.take());
        }
    }
}

// ----- Runner --------------------------------------------------------------

enum Line {
    Stdout(String),
    Stderr(String),
}

/// Spawn `program` with `args` (no shell), stream every line to `on_line`
/// as it arrives, and kill the whole process tree if `cancel` fires.
/// Returns captured stdout lines and joined stderr.
pub async fn run_process<F>(
    program: &Path,
    args: &[String],
    cancel: CancellationToken,
    mut on_line: F,
) -> Result<ProcessOutput, DlError>
where
    F: FnMut(bool, &str), // (is_stdout, line)
{
    if !program.exists() {
        return Err(DlError::new(crate::error::ErrorKind::EngineMissing)
            .with_detail(format!("engine binary not found: {}", program.display())));
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW = 0x0800_0000 (spec §5).
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd.spawn().map_err(DlError::from)?;
    let job = child
        .id()
        .map(ManagedJob::assign)
        .unwrap_or(ManagedJob::assign(0));

    let (tx, mut rx) = mpsc::channel::<Line>(128);
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        readers.push(tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(Line::Stdout(line)).await.is_err() {
                    break;
                }
            }
        }));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        readers.push(tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(Line::Stderr(line)).await.is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);

    let mut output = ProcessOutput::default();
    let mut stderr_parts: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                output.cancelled = true;
                job.kill();
                let _ = child.kill().await;
                break;
            }
            msg = rx.recv() => {
                match msg {
                    Some(Line::Stdout(line)) => { on_line(true, &line); output.stdout.push(line); }
                    Some(Line::Stderr(line)) => { on_line(false, &line); stderr_parts.push(line); }
                    None => break,
                }
            }
        }
    }
    // Drain whatever arrived before EOF/cancel so logs stay complete.
    while let Ok(msg) = rx.try_recv() {
        match msg {
            Line::Stdout(line) => {
                on_line(true, &line);
                output.stdout.push(line);
            }
            Line::Stderr(line) => {
                on_line(false, &line);
                stderr_parts.push(line);
            }
        }
    }
    let status = if output.cancelled {
        None
    } else {
        child.wait().await.ok().and_then(|s| s.code())
    };
    output.exit_code = status;
    output.stderr = stderr_parts.join("\n");
    for r in readers {
        r.abort();
    }
    if output.cancelled {
        return Err(DlError::cancelled().with_detail(output.stderr));
    }
    Ok(output)
}

/// Convenience non-streaming capture (probe / version checks).
pub async fn capture(program: &Path, args: &[String]) -> Result<ProcessOutput, DlError> {
    run_process(program, args, CancellationToken::new(), |_, _| {}).await
}
