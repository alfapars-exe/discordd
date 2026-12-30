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
//   close  CTRL_CLOSE_EVENT, only with CTRLRUN_PTY=1 (see the end of the file)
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
    if std::env::var_os("CTRLRUN_PTY").is_some_and(|v| v == "1") {
        pty::run(program, args.collect());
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

// ---- CTRL_CLOSE_EVENT through a pseudoconsole (CTRLRUN_PTY=1)
//
// GenerateConsoleCtrlEvent raises only CTRL_C_EVENT and CTRL_BREAK_EVENT.
// CTRL_CLOSE_EVENT comes from the console host when its console goes away.
// With CTRLRUN_PTY=1 the child is started on a pseudoconsole of its own
// (CreatePseudoConsole), headless and shared with no other process, and the
// command "close" closes it (ClosePseudoConsole): the console host then
// sends CTRL_CLOSE_EVENT to the processes attached to it, which is the
// child alone, and ends them if they are still there after the system's
// grace period. The child's stdout and stderr are this helper's, as in the
// default mode; the pseudoconsole's own output is read and discarded.
// CTRL_LOGOFF_EVENT and CTRL_SHUTDOWN_EVENT come only from a real logoff or
// shutdown of the machine; nothing here raises them.

mod pty {
    use super::{CTRL_BREAK_EVENT, CTRL_C_EVENT, GetLastError, TerminateProcess, ack, kill_with_helper, raise};
    use core::ffi::c_void;
    use std::io::BufRead;

    type Handle = *mut c_void;

    #[repr(C)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        x: u32,
        y: u32,
        x_size: u32,
        y_size: u32,
        x_count_chars: u32,
        y_count_chars: u32,
        fill_attribute: u32,
        flags: u32,
        show_window: u16,
        cb_reserved2: u16,
        reserved2: *mut u8,
        std_input: Handle,
        std_output: Handle,
        std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        info: StartupInfoW,
        attributes: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        pid: u32,
        tid: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(read: *mut Handle, write: *mut Handle, attributes: *const c_void, size: u32) -> i32;
        fn CreatePseudoConsole(size: Coord, input: Handle, output: Handle, flags: u32, pc: *mut Handle) -> i32;
        fn ClosePseudoConsole(pc: Handle);
        fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> i32;
        fn UpdateProcThreadAttribute(list: *mut c_void, flags: u32, attribute: usize, value: *const c_void, size: usize, previous: *mut c_void, returned: *mut usize) -> i32;
        fn CreateProcessW(app: *const u16, command: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, cwd: *const u16, startup: *const StartupInfoW, info: *mut ProcessInformation) -> i32;
        fn GetStdHandle(which: u32) -> Handle;
        fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
        fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
        fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
        fn ReadFile(h: Handle, buf: *mut u8, len: u32, read: *mut u32, overlapped: *mut c_void) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;

    /// One argument as CommandLineToArgvW reads it back.
    fn quote(arg: &std::ffi::OsStr) -> String {
        let s = arg.to_string_lossy();
        if !s.is_empty() && !s.contains([' ', '\t', '"']) {
            return s.into_owned();
        }
        let mut out = String::from("\"");
        let mut slashes = 0;
        for c in s.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(slashes * 2 + 1));
                    out.push('"');
                    slashes = 0;
                }
                _ => {
                    out.push_str(&"\\".repeat(slashes));
                    out.push(c);
                    slashes = 0;
                }
            }
        }
        out.push_str(&"\\".repeat(slashes * 2));
        out.push('"');
        out
    }

    pub fn run(program: std::ffi::OsString, args: Vec<std::ffi::OsString>) -> ! {
        unsafe {
            let mut in_read: Handle = std::ptr::null_mut();
            let mut in_write: Handle = std::ptr::null_mut();
            let mut out_read: Handle = std::ptr::null_mut();
            let mut out_write: Handle = std::ptr::null_mut();
            if CreatePipe(&mut in_read, &mut in_write, std::ptr::null(), 0) == 0
                || CreatePipe(&mut out_read, &mut out_write, std::ptr::null(), 0) == 0
            {
                eprintln!("ctrlrun: CreatePipe: {}", GetLastError());
                std::process::exit(2);
            }
            let mut pc: Handle = std::ptr::null_mut();
            let hr = CreatePseudoConsole(Coord { x: 120, y: 30 }, in_read, out_write, 0, &mut pc);
            if hr != 0 {
                eprintln!("ctrlrun: CreatePseudoConsole: {hr:#x}");
                std::process::exit(2);
            }
            // The pseudoconsole holds its own references to these.
            CloseHandle(in_read);
            CloseHandle(out_write);
            // What the console host writes is read and dropped, or it
            // blocks (and ClosePseudoConsole with it).
            let out_read = out_read as usize;
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let mut n = 0u32;
                while ReadFile(out_read as Handle, buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) != 0 && n > 0 {}
            });
            let mut size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut list = vec![0u8; size];
            if InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), 1, 0, &mut size) == 0
                || UpdateProcThreadAttribute(
                    list.as_mut_ptr().cast(),
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                    pc as *const c_void,
                    std::mem::size_of::<Handle>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
            {
                eprintln!("ctrlrun: attribute list: {}", GetLastError());
                std::process::exit(2);
            }
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let stderr = GetStdHandle(STD_ERROR_HANDLE);
            SetHandleInformation(stdout, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            SetHandleInformation(stderr, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            let mut info: StartupInfoExW = std::mem::zeroed();
            info.info.cb = std::mem::size_of::<StartupInfoExW>() as u32;
            info.info.flags = STARTF_USESTDHANDLES;
            info.info.std_output = stdout;
            info.info.std_error = stderr;
            info.attributes = list.as_mut_ptr().cast();
            let mut line = quote(&program);
            for a in &args {
                line.push(' ');
                line.push_str(&quote(a));
            }
            let mut wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
            let mut pi: ProcessInformation = std::mem::zeroed();
            if CreateProcessW(
                std::ptr::null(),
                wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                std::ptr::null(),
                &info.info,
                &mut pi,
            ) == 0
            {
                eprintln!("ctrlrun: cannot start {program:?}: {}", GetLastError());
                std::process::exit(2);
            }
            CloseHandle(pi.thread);
            let pid = pi.pid;
            ack(&format!("started {pid}"));
            kill_with_helper(pi.process);
            let process = pi.process as usize;
            let pc = pc as usize;
            std::thread::spawn(move || {
                let stdin = std::io::stdin();
                for line in stdin.lock().lines() {
                    let Ok(line) = line else { break };
                    let command = line.trim().to_string();
                    let result = match command.as_str() {
                        "c" => raise(pid, CTRL_C_EVENT),
                        "break" => raise(pid, CTRL_BREAK_EVENT),
                        "close" => {
                            // ClosePseudoConsole may wait for the console
                            // host to end: off this thread.
                            std::thread::spawn(move || ClosePseudoConsole(pc as Handle));
                            Ok(())
                        }
                        "kill" => {
                            if TerminateProcess(process as Handle, 137) == 0 {
                                Err(GetLastError())
                            } else {
                                Ok(())
                            }
                        }
                        "" => continue,
                        _ => Err(0),
                    };
                    match result {
                        Ok(()) => ack(&format!("sent {command} ok")),
                        Err(code) => ack(&format!("sent {command} error {code}")),
                    }
                }
            });
            WaitForSingleObject(process as Handle, u32::MAX);
            let mut code = 1u32;
            GetExitCodeProcess(process as Handle, &mut code);
            ack(&format!("exited {code}"));
            std::process::exit(code as i32);
        }
    }
}
