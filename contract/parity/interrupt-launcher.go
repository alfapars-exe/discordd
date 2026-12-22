//go:build ignore

// A launcher for parity scripts that have to interrupt a server the way an
// operator's Ctrl+Break or a service manager does, instead of killing it.
//
// It starts the program named by HICHAT_PARITY_TARGET in a process group of
// its own, with this process's arguments, environment, working directory
// and output. When the file named by HICHAT_PARITY_BREAK_FILE appears it
// removes the file and sends the group CTRL_BREAK, which Go's os/signal
// delivers as os.Interrupt and tokio as ctrl_break. When the program ends
// its exit code is written to "<break file>.exit" and becomes this
// process's own.
//
// The program is put in a job that ends with the launcher, so that killing
// the launcher alone never leaves the program behind.
//
// Windows only, like the harness (taskkill).
// Build: go build -o launcher.exe contract/parity/interrupt-launcher.go
package main

import (
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"syscall"
	"time"
	"unsafe"
)

// JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
type jobLimits struct {
	PerProcessUserTimeLimit, PerJobUserTimeLimit int64
	LimitFlags                                   uint32
	MinimumWorkingSetSize, MaximumWorkingSetSize uintptr
	ActiveProcessLimit                           uint32
	Affinity                                     uintptr
	PriorityClass, SchedulingClass               uint32
	IoInfo                                       [6]uint64
	ProcessMemoryLimit, JobMemoryLimit           uintptr
	PeakProcessMemoryUsed, PeakJobMemoryUsed     uintptr
}

// killWithLauncher assigns the process to a job whose last handle is this
// process's: the system ends the job's processes when the launcher goes.
func killWithLauncher(pid int) {
	const (
		processTerminate, processSetQuota = 0x0001, 0x0100
		extendedLimitInformation          = 9
		killOnJobClose                    = 0x2000
	)
	kernel := syscall.NewLazyDLL("kernel32.dll")
	job, _, err := kernel.NewProc("CreateJobObjectW").Call(0, 0)
	if job == 0 {
		fmt.Fprintln(os.Stderr, "launcher: CreateJobObject:", err)
		return
	}
	limits := jobLimits{LimitFlags: killOnJobClose}
	if r, _, err := kernel.NewProc("SetInformationJobObject").Call(job, extendedLimitInformation,
		uintptr(unsafe.Pointer(&limits)), unsafe.Sizeof(limits)); r == 0 {
		fmt.Fprintln(os.Stderr, "launcher: SetInformationJobObject:", err)
		return
	}
	proc, err := syscall.OpenProcess(processTerminate|processSetQuota, false, uint32(pid))
	if err != nil {
		fmt.Fprintln(os.Stderr, "launcher: OpenProcess:", err)
		return
	}
	defer syscall.CloseHandle(proc)
	if r, _, err := kernel.NewProc("AssignProcessToJobObject").Call(job, uintptr(proc)); r == 0 {
		fmt.Fprintln(os.Stderr, "launcher: AssignProcessToJobObject:", err)
	}
}

func main() {
	target, flag := os.Getenv("HICHAT_PARITY_TARGET"), os.Getenv("HICHAT_PARITY_BREAK_FILE")
	if target == "" || flag == "" {
		fmt.Fprintln(os.Stderr, "launcher: set HICHAT_PARITY_TARGET and HICHAT_PARITY_BREAK_FILE")
		os.Exit(2)
	}
	_ = os.Remove(flag + ".exit")
	cmd := exec.Command(target, os.Args[1:]...)
	cmd.Stdout, cmd.Stderr = os.Stdout, os.Stderr
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: syscall.CREATE_NEW_PROCESS_GROUP}
	if err := cmd.Start(); err != nil {
		fmt.Fprintln(os.Stderr, "launcher:", err)
		os.Exit(2)
	}
	killWithLauncher(cmd.Process.Pid)
	go func() {
		for {
			if _, err := os.Stat(flag); err == nil {
				_ = os.Remove(flag)
				proc := syscall.NewLazyDLL("kernel32.dll").NewProc("GenerateConsoleCtrlEvent")
				if r, _, e := proc.Call(syscall.CTRL_BREAK_EVENT, uintptr(cmd.Process.Pid)); r == 0 {
					fmt.Fprintln(os.Stderr, "launcher: GenerateConsoleCtrlEvent:", e)
				}
			}
			time.Sleep(10 * time.Millisecond)
		}
	}()
	_ = cmd.Wait()
	code := cmd.ProcessState.ExitCode()
	_ = os.WriteFile(flag+".exit", []byte(strconv.Itoa(code)), 0o600)
	os.Exit(code)
}
