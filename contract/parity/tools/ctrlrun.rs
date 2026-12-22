// ctrlrun: starts one program in a console of its own and delivers console
// control events to that console only. Windows has no way to signal a single
// process: GenerateConsoleCtrlEvent reaches every process attached to the
// caller's console (or one process group of it). So the child gets a private,
// windowless console (CREATE_NO_WINDOW) that nothing else is attached to, and
// for each event this helper attaches to that console, raises the event and
// detaches again. The helper swallows the event itself; no other process on
// the machine shares the console, so none can receive it.
//
// Usage: ctrlrun <program> [args...]
// The child inherits this process's stdout and stderr. Commands are read from
// stdin, one per line:
//   c      CTRL_C_EVENT      (Go: os.Interrupt)
//   break  CTRL_BREAK_EVENT  (Go: os.Interrupt)
//   kill   TerminateProcess, exit code 137
// A line "sent <command> <ok|error N>" is written to stdout's sibling, the
// file named by CTRLRUN_ACK when set. The helper exits with the child's exit
// code when the child exits (stdin closing does not end it). The child is
// put in a job that ends with the helper, so killing the helper alone never
// leaves the server behind.
//
// Build: rustc -O --edition 2024 ctrlrun.rs   (no crates; Windows only)
#![cfg(windows)]

use std::io::{BufRead, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FreeConsole() -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    fn TerminateProcess(process: *mut core::ffi::c_void, code: u32) -> i32;
    fn GetLastError() -> u32;
    fn CreateJobObjectW(attributes: *const core::ffi::c_void, name: *const u16) -> *mut core::ffi::c_void;
    fn SetInformationJobObject(job: *mut core::ffi::c_void, class: u32, info: *const core::ffi::c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: *mut core::ffi::c_void, process: *mut core::ffi::c_void) -> i32;
}

/// JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
#[repr(C)]
#[derive(Default)]
struct JobLimits {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
    io_info: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

/// Puts the process in a job whose only handle is this helper's: the
/// system ends the job's processes when the helper goes, however it goes.
fn kill_with_helper(process: *mut core::ffi::c_void) {
    const EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            eprintln!("ctrlrun: CreateJobObject: {}", GetLastError());
            return;
        }
        let limits = JobLimits { limit_flags: KILL_ON_JOB_CLOSE, ..JobLimits::default() };
        let info = &limits as *const JobLimits as *const core::ffi::c_void;
        if SetInformationJobObject(job, EXTENDED_LIMIT_INFORMATION, info, std::mem::size_of::<JobLimits>() as u32) == 0 {
            eprintln!("ctrlrun: SetInformationJobObject: {}", GetLastError());
            return;
        }
        if AssignProcessToJobObject(job, process) == 0 {
            eprintln!("ctrlrun: AssignProcessToJobObject: {}", GetLastError());
        }
        // The job handle stays open for the helper's life.
    }
}

/// The helper is attached to the child's console while it raises an event,
/// so the event reaches it too: handled, nothing to do.
unsafe extern "system" fn swallow(_event: u32) -> i32 {
    1
}

fn ack(line: &str) {
    if let Ok(path) = std::env::var("CTRLRUN_ACK") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn raise(pid: u32, event: u32) -> Result<(), u32> {
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return Err(GetLastError());
        }
        // Handlers registered without a console do not apply to the one
        // just attached: register again, or the event ends this helper.
        if SetConsoleCtrlHandler(Some(swallow), 1) == 0 {
            let code = GetLastError();
            FreeConsole();
            return Err(code);
        }
        // Group 0: every process attached to this console, which is the
        // child (and what it started) and this helper.
        let ok = GenerateConsoleCtrlEvent(event, 0);
        let code = GetLastError();
        // Stay attached until the event has been dispatched; detaching at
        // once can drop it.
        std::thread::sleep(std::time::Duration::from_millis(200));
        FreeConsole();
        if ok == 0 { Err(code) } else { Ok(()) }
    }
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(program) = args.next() else {
        eprintln!("usage: ctrlrun <program> [args...]");
        std::process::exit(2);
    };
    unsafe {
        // Leave whatever console the caller had: the child must not share it.
        FreeConsole();
        // Clear an inherited "ignore Ctrl+C" so the child starts with the
        // default, then swallow events in this process.
        SetConsoleCtrlHandler(None, 0);
        SetConsoleCtrlHandler(Some(swallow), 1);
    }
    let mut child = match Command::new(&program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ctrlrun: cannot start {program:?}: {e}");
            std::process::exit(2);
        }
    };
    let pid = child.id();
    ack(&format!("started {pid}"));
    kill_with_helper(child.as_raw_handle() as *mut core::ffi::c_void);
    let handle = child.as_raw_handle() as usize;
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let command = line.trim();
            let result = match command {
                "c" => raise(pid, CTRL_C_EVENT),
                "break" => raise(pid, CTRL_BREAK_EVENT),
                "kill" => unsafe {
                    if TerminateProcess(handle as *mut core::ffi::c_void, 137) == 0 {
                        Err(GetLastError())
                    } else {
                        Ok(())
                    }
                },
                "" => continue,
                _ => Err(0),
            };
            match result {
                Ok(()) => ack(&format!("sent {command} ok")),
                Err(code) => ack(&format!("sent {command} error {code}")),
            }
        }
    });
    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    ack(&format!("exited {code}"));
    std::process::exit(code);
}
