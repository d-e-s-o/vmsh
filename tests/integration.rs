//! Integration tests for `vmsh`.

use std::borrow::Cow;
use std::convert::identity;
use std::env;
use std::env::current_dir;
use std::env::home_dir;
use std::env::temp_dir;
use std::fs;
use std::fs::File;
use std::fs::remove_file;
use std::io;
use std::io::Read as _;
use std::io::Write as _;
use std::net::TcpListener;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::io::FromRawFd as _;
use std::os::unix::io::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::ptr;
use std::thread::spawn;

use tempfile::NamedTempFile;
use tempfile::TempDir;

use vmsh::KernelFormat;
use vmsh::hostname;


/// Builder for running commands inside a VM.
struct Vm {
  vmsh: Option<PathBuf>,
  kernel: Option<PathBuf>,
  args: Vec<String>,
  env_vars: Vec<(String, String)>,
  cwd: Option<PathBuf>,
}

impl Vm {
  fn new() -> Self {
    Self {
      vmsh: None,
      kernel: None,
      args: Vec::new(),
      env_vars: Vec::new(),
      cwd: None,
    }
  }

  fn vmsh(mut self, path: &Path) -> Self {
    self.vmsh = Some(path.to_path_buf());
    self
  }

  fn kernel(mut self, path: &Path) -> Self {
    self.kernel = Some(path.to_path_buf());
    self
  }

  fn arg(mut self, arg: &str) -> Self {
    let () = self.args.push(arg.to_string());
    self
  }

  fn env(mut self, key: &str, value: &str) -> Self {
    let () = self.env_vars.push((key.to_string(), value.to_string()));
    self
  }

  fn cwd(mut self, path: &Path) -> Self {
    self.cwd = Some(path.to_path_buf());
    self
  }

  fn vmsh_path(&self) -> Cow<'_, Path> {
    self
      .vmsh
      .as_deref()
      .map(Cow::Borrowed)
      .unwrap_or_else(|| Cow::Borrowed(Path::new(env!("CARGO_BIN_EXE_vmsh"))))
  }

  fn kernel_path(&self) -> Option<Cow<'_, Path>> {
    fn absolutize<'path, P>(path: P) -> Cow<'path, Path>
    where
      P: AsRef<Path>,
      Cow<'path, Path>: From<P>,
    {
      if path.as_ref().is_relative() {
        let abs = current_dir().expect("failed to get current dir").join(path);
        Cow::Owned(abs)
      } else {
        Cow::from(path)
      }
    }

    if let Some(kernel) = &self.kernel {
      // Resolve relative paths against the original working directory
      // (before any `.cwd()` override takes effect).
      Some(absolutize(kernel))
    } else if self.vmsh.is_none() {
      // Fall back to `VMSH_KERNEL` only when no custom `vmsh` binary is
      // set (custom binaries may have an embedded kernel).
      let path = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
      Some(absolutize(path))
    } else {
      None
    }
  }

  fn apply_env(&self, cmd: &mut Command) {
    for (key, value) in &self.env_vars {
      cmd.env(key, value);
    }
  }

  fn apply_cwd(&self, cmd: &mut Command) {
    if let Some(dir) = &self.cwd {
      cmd.current_dir(dir);
    }
  }

  /// Run a shell snippet inside the VM via stdin.
  fn run_shell(&self, input: &str) -> Output {
    let mut cmd = Command::new(self.vmsh_path().as_os_str());
    let () = self.apply_env(&mut cmd);
    let () = self.apply_cwd(&mut cmd);

    let _cmd = cmd.args(&self.args);
    if let Some(kernel) = self.kernel_path() {
      let _cmd = cmd.arg("--kernel").arg(kernel.as_os_str());
    }
    cmd
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()
      .and_then(|mut child| {
        child.stdin.take().unwrap().write_all(input.as_bytes())?;
        child.wait_with_output()
      })
      .expect("failed to run vmsh")
  }

  /// Run a command inside the VM via `-- cmd args...`.
  fn run(&self, args: &[&str]) -> Output {
    let mut cmd = Command::new(self.vmsh_path().as_os_str());
    let () = self.apply_env(&mut cmd);
    let () = self.apply_cwd(&mut cmd);

    let _cmd = cmd.args(&self.args);
    if let Some(kernel) = self.kernel_path() {
      let _cmd = cmd.arg("--kernel").arg(kernel.as_os_str());
    }
    cmd
      .arg("--")
      .args(args)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()
      .and_then(Child::wait_with_output)
      .expect("failed to run vmsh")
  }
}


/// Test that a successful shell command exits with 0.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn exit_success() {
  let output = Vm::new().run_shell("true\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
}

/// Check that a non-zero shell exit code is propagated.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn exit_failure() {
  let output = Vm::new().run_shell("exit 42\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(42),
    "unexpected exit code; stderr:\n{stderr}",
  );
}

/// Verify that guest stdout is forwarded to the host.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn stdout_capture() {
  let output = Vm::new().run_shell("echo hello\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "hello\n",
    "stdout should be 'hello\\n', got: {stdout:?}",
  );
}

/// Test that guest stderr is captured separately from stdout.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn stderr_capture() {
  let output = Vm::new().run_shell("echo err >&2\n");
  let stdout = String::from_utf8_lossy(&output.stdout);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    stderr, "err\n",
    "stderr should be 'err\\n', got: {stderr:?}",
  );
  assert!(stdout.is_empty(), "stdout should be empty, got: {stdout:?}");
}

/// Check that `--verbose` emits boot messages on stderr without
/// polluting stdout.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn verbose_boot_on_stderr() {
  let output = Vm::new().arg("--verbose").run_shell("echo hello\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "hello\n",
    "stdout should still be clean with --verbose, got: {stdout:?}",
  );
  assert!(
    !stderr.is_empty(),
    "stderr should contain boot messages with --verbose",
  );
}

/// Verify that `-vv` produces more `stderr` output than `-v`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn very_verbose_more_output() {
  let v1 = Vm::new().arg("-v").run_shell("true\n");
  let v2 = Vm::new().arg("-vv").run_shell("true\n");
  let v1_stderr = String::from_utf8_lossy(&v1.stderr);
  let v2_stderr = String::from_utf8_lossy(&v2.stderr);
  assert_eq!(
    v1.status.code(),
    Some(0),
    "unexpected exit code for -v; stderr:\n{v1_stderr}",
  );
  assert_eq!(
    v2.status.code(),
    Some(0),
    "unexpected exit code for -vv; stderr:\n{v2_stderr}",
  );
  assert!(
    v2.stderr.len() > v1.stderr.len(),
    "-vv should produce more stderr than -v ({} vs {} bytes)",
    v2.stderr.len(),
    v1.stderr.len(),
  );
}

/// Test that `-- /bin/true` produces exit code 0.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn command_exit_success() {
  let output = Vm::new().run(&["/bin/true"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
}

/// Check that a non-zero `--` command exit code is propagated.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn command_exit_failure() {
  let output = Vm::new().run(&["/bin/sh", "-c", "exit 42"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(42),
    "unexpected exit code; stderr:\n{stderr}",
  );
}

/// Verify that `stdout` from a `--` command is captured.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn command_stdout() {
  let output = Vm::new().run(&["/bin/echo", "hello"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "hello\n",
    "stdout should be 'hello\\n', got: {stdout:?}",
  );
}

/// Test that `stderr` from a `--` command is captured separately from
/// `stdout`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn command_stderr() {
  let output = Vm::new().run(&["/bin/sh", "-c", "echo err >&2"]);
  let stdout = String::from_utf8_lossy(&output.stdout);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    stderr, "err\n",
    "stderr should be 'err\\n', got: {stderr:?}",
  );
  assert!(stdout.is_empty(), "stdout should be empty, got: {stdout:?}");
}

/// Check that multiple arguments after `--` are forwarded to the guest
/// command.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn command_with_arguments() {
  let output = Vm::new().run(&["/bin/echo", "foo", "bar", "baz"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "foo bar baz\n",
    "stdout should be 'foo bar baz\\n', got: {stdout:?}",
  );
}

/// Verify that the guest can read host files via the virtiofs-shared
/// root.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn guest_sees_host_filesystem() {
  // Create a temporary file on the host with unique content.
  let marker = format!("vmsh-test-{}", process::id());
  let mut file = NamedTempFile::new().expect("failed to create temp file on host");
  let () = file
    .write_all(marker.as_bytes())
    .expect("failed to write temp file on host");

  // Read that file from inside the guest via the virtiofs-shared root.
  let path_str = file.path().to_str().unwrap();
  let output = Vm::new().run(&["/bin/cat", path_str]);

  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, marker,
    "guest should see host file contents, got: {stdout:?}",
  );
}

/// Test that files written by the guest appear on the host, owned by
/// the invoking user.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn guest_writes_to_host_filesystem() {
  let dir = TempDir::new().expect("failed to create temp dir on host");

  let file_path = dir.path().join("output.txt");
  let file_path_str = file_path.to_str().unwrap();
  let content = "written_by_guest";

  let share_arg = format!("--share-rw={}", dir.path().display());
  let output = Vm::new().arg(&share_arg).run(&[
    "/bin/sh",
    "-c",
    &format!("echo -n {content} > {file_path_str}"),
  ]);

  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );

  let meta = fs::metadata(&file_path).expect("file written by guest should exist on host");
  let host_content =
    fs::read_to_string(&file_path).expect("file written by guest should be readable on host");
  assert_eq!(
    host_content, content,
    "host file should contain guest-written content, got: {host_content:?}",
  );
  // SAFETY: `getuid` is always safe.
  let expected_uid = unsafe { libc::getuid() };
  assert_eq!(
    meta.uid(),
    expected_uid,
    "guest-created file should be host-owned by the invoking user (uid {expected_uid}), \
     got uid {}",
    meta.uid(),
  );
}

/// Check that the guest process runs as uid 0 / gid 0.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn guest_runs_as_root() {
  let output = Vm::new().run(&["/usr/bin/id", "-u"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(stdout.trim(), "0", "guest uid should be 0, got: {stdout:?}");
}

/// Verify that a host file owned by the invoking user appears as
/// root-owned inside the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn host_owned_file_appears_as_root_in_guest() {
  let file = NamedTempFile::new().expect("failed to create temp file on host");
  let path_str = file.path().to_str().unwrap();

  let output = Vm::new().run(&["/usr/bin/stat", "-c", "%u %g", path_str]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout.trim(),
    "0 0",
    "host file owned by invoking user should appear as 0 0 in guest, got: {stdout:?}",
  );
}

/// Verify that with `--no-uid-map` the user-namespace setup is skipped.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn no_uid_map_keeps_host_uids() {
  let file = NamedTempFile::new().expect("failed to create temp file on host");
  let path_str = file.path().to_str().unwrap();

  let output = Vm::new()
    .arg("--no-uid-map")
    .run(&["/usr/bin/stat", "-c", "%u", path_str]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  // SAFETY: `getuid` is always safe to call.
  let host_uid = unsafe { libc::getuid() };
  assert_eq!(
    stdout.trim(),
    host_uid.to_string(),
    "with --no-uid-map, host-owned file should appear as host uid ({host_uid}) in the guest, \
     got: {stdout:?}",
  );
}

/// Verify that a host file owned by some other uid (e.g. `root` on a
/// typical system) appears as the overflow uid (65534, `nobody`) in
/// the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn unmapped_host_file_appears_as_overflow_in_guest() {
  let output = Vm::new().run(&["/usr/bin/stat", "-c", "%u", "/etc/passwd"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout.trim(),
    "65534",
    "/etc/passwd (owned by host root) should appear as overflow uid 65534 in guest, \
     got: {stdout:?}",
  );
}

/// Check that the guest's working directory matches the host cwd.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn working_directory() {
  let dir = TempDir::new().expect("failed to create temp dir on host");
  let output = Vm::new().cwd(dir.path()).run(&["/bin/pwd"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  let expected = dir.path().to_str().unwrap();
  assert_eq!(
    stdout.trim(),
    expected,
    "guest working directory should match host cwd, got: {stdout:?}",
  );
}

/// Verify that `/proc` is mounted and functional in the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn proc_mount() {
  let output = Vm::new().run(&["/bin/cat", "/proc/self/comm"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "/proc/self/comm should be readable; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout.trim(),
    "cat",
    "/proc/self/comm should report 'cat', got: {stdout:?}",
  );
}

/// Test that `/dev/null` is available in the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn dev_null_availability() {
  // `/dev/null` works
  let output = Vm::new().run(&["/bin/sh", "-c", "echo gone > /dev/null && echo ok"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "/dev/null redirect should succeed; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout.trim(),
    "ok",
    "/dev/null redirect should work, got: {stdout:?}",
  );
}

/// Check that `/dev/std{in,out,err}` are symlinks to
/// `/proc/self/fd/{0,1,2}`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn dev_stdin_stdout_stderr_symlinks() {
  let output = Vm::new().run(&[
    "/bin/sh",
    "-c",
    "test -L /dev/stdin && test -L /dev/stdout && test -L /dev/stderr \
     && readlink /dev/stdin && readlink /dev/stdout && readlink /dev/stderr",
  ]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "/dev/stdin, /dev/stdout, /dev/stderr should be symlinks; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  let lines = stdout.trim().lines().collect::<Vec<&str>>();
  assert_eq!(
    lines,
    &["/proc/self/fd/0", "/proc/self/fd/1", "/proc/self/fd/2"],
    "symlinks should point to /proc/self/fd/{{0,1,2}}, got: {lines:?}",
  );
}

/// Verify that with a real TTY on the host, the guest sees fd 0 as a
/// working TTY (`/dev/console`).
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn interactive_tty_is_console() {
  let mut master = -1;
  let mut slave = -1;
  // SAFETY: FD pointers come from references and remaining NULL
  //         pointers are acceptable as per contract.
  let rc = unsafe {
    libc::openpty(
      &mut master,
      &mut slave,
      ptr::null_mut(),
      ptr::null(),
      ptr::null(),
    )
  };
  assert_eq!(rc, 0, "openpty failed: {}", io::Error::last_os_error());
  // SAFETY: `openpty` succeeded, so both fds are valid and owned.
  let master = unsafe { OwnedFd::from_raw_fd(master) };
  // SAFETY: `openpty` succeeded, so both fds are valid and owned.
  let slave = unsafe { OwnedFd::from_raw_fd(slave) };

  // Manufacture out own `Command` here, similar to what `Vm` does. The
  // important thing is that we do not want to use `Stdio::piped()`,
  // which causes libkrun to create `krun-std{in,out,err}` virtio ports
  // and init to `dup2` those onto fd 0/1/2 in the child -- bypassing
  // the `/dev/console` reopen. To hit the `/dev/console` path we have
  // to hand in a real TTY, which we fabricate with `openpty(3)`.
  let vm = Vm::new();
  let mut cmd = Command::new(vm.vmsh_path().as_os_str());
  let () = vm.apply_env(&mut cmd);
  let mut child = cmd
    .arg("--kernel")
    .arg(vm.kernel_path().unwrap().as_os_str())
    .arg("--")
    .arg("/usr/bin/tty")
    .stdin(slave.try_clone().unwrap())
    .stdout(slave.try_clone().unwrap())
    .stderr(slave)
    .spawn()
    .expect("failed to spawn vmsh");

  // Drop the `Command` so any slave fds still held by its `Stdio`
  // configuration are closed; otherwise the parent keeps the slave open
  // and the master never sees EOF after the child exits.
  drop(cmd);

  // Drain the master in a thread. Both guest and libkrun may write here
  // and we must keep reading until the slave closes (which happens when
  // the child exits) or `read` returns `EIO`.
  let reader = spawn(move || {
    let mut buf = Vec::new();
    let mut master = File::from(master);
    let _result = master.read_to_end(&mut buf);
    buf
  });

  let status = child.wait().expect("wait failed");
  let output = reader.join().expect("reader panicked");
  let output_str = String::from_utf8_lossy(&output);

  assert!(
    status.success(),
    "tty exited with {:?}; output:\n{output_str}",
    status.code(),
  );
  assert!(
    output_str.contains("/dev/console"),
    "expected `/dev/console` in tty output, got: {output_str:?}",
  );
}

/// Verify that the loopback interface is up in the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn loopback_device() {
  let output = Vm::new().run(&["/bin/cat", "/sys/class/net/lo/operstate"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "loopback operstate should be readable; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert!(
    stdout.trim() == "up" || stdout.trim() == "unknown",
    "loopback should be 'up' or 'unknown', got: {stdout:?}",
  );
}

/// Check that `vmsh` correctly sets the host name.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn hostname_setting() {
  let output = Vm::new().run(&["/usr/bin/hostname"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let host_name = hostname().unwrap();
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(stdout.trim(), host_name);
}

/// Make sure that the `HOME` variable is set correctly.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn home_setting() {
  let output = Vm::new().run(&["/bin/sh", "-c", "echo $HOME"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(Path::new(stdout.trim()), home_dir().unwrap());
}

/// Test that `--all-envs` forwards host env vars to the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn env_passthrough() {
  let output = Vm::new()
    .arg("--all-envs")
    .env("__VMSH_TEST_MARKER", "hello_from_host")
    .run(&["/bin/sh", "-c", "echo $__VMSH_TEST_MARKER"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "hello_from_host\n",
    "host env var should be visible in guest, got: {stdout:?}",
  );
}

/// Check that `--env=KEY=VALUE` sets an explicit env var in the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn env_explicit_value() {
  let output = Vm::new()
    .arg("--env=FOO=bar")
    .run(&["/bin/sh", "-c", "echo $FOO"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "bar\n",
    "explicit --env=FOO=bar should be visible in guest, got: {stdout:?}",
  );
}

/// Verify that `--env=KEY` forwards the host's value for that key into
/// the guest.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn env_passthrough_specific() {
  let output = Vm::new()
    .arg("--env=__VMSH_TEST_MARKER")
    .env("__VMSH_TEST_MARKER", "specific_value")
    .run(&["/bin/sh", "-c", "echo $__VMSH_TEST_MARKER"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "specific_value\n",
    "--env=KEY should forward the host value, got: {stdout:?}",
  );
}

/// Test that `--env=KEY=VALUE` overrides the same key from
/// `--all-envs`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn env_override_with_all_envs() {
  let output = Vm::new()
    .arg("--all-envs")
    .arg("--env=__VMSH_TEST_MARKER=overridden")
    .env("__VMSH_TEST_MARKER", "original")
    .run(&["/bin/sh", "-c", "echo $__VMSH_TEST_MARKER"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "overridden\n",
    "--env should override --all-envs, got: {stdout:?}",
  );
}


/// Check whether a host tool is available in `$PATH`.
fn has_tool(name: &str) -> bool {
  Command::new(name)
    .arg("--version")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .is_ok()
}


/// Return the decompression command for a compressed kernel format.
fn decompress_cmd(format: KernelFormat) -> (&'static str, &'static [&'static str]) {
  match format {
    KernelFormat::Gz => ("gzip", &["-d", "-c"]),
    KernelFormat::Bz2 => ("bzip2", &["-d", "-c"]),
    KernelFormat::Zstd => ("zstd", &["-d", "-c", "-q"]),
    KernelFormat::Elf => unreachable!("ELF kernels do not need decompression"),
  }
}


/// Get a raw ELF kernel, decompressing `VMSH_KERNEL` if necessary.
///
/// Returns the path and an optional temp file handle that keeps the
/// decompressed file alive.
fn ensure_elf_kernel() -> (PathBuf, Option<NamedTempFile>) {
  let kernel_path = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
  let format = vmsh::detect_kernel_format(&kernel_path).expect("failed to detect kernel format");

  if format == KernelFormat::Elf {
    return (kernel_path, None);
  }

  let (tool, args) = decompress_cmd(format);
  let output = Command::new(tool)
    .args(args)
    .arg(&kernel_path)
    .stderr(Stdio::piped())
    .output()
    .unwrap_or_else(|e| panic!("failed to run {tool}: {e}"));
  assert!(
    output.status.success(),
    "{tool} decompression failed: {}",
    String::from_utf8_lossy(&output.stderr),
  );

  let mut tmp = NamedTempFile::new().expect("failed to create temp file");
  let () = tmp
    .write_all(&output.stdout)
    .expect("failed to write decompressed kernel");
  (tmp.path().to_path_buf(), Some(tmp))
}


/// Compress an ELF kernel using a host tool, returning a temp file with
/// the compressed data.
fn compress_kernel(tool: &str, args: &[&str]) -> NamedTempFile {
  let (elf_path, _elf_guard) = ensure_elf_kernel();
  let output = Command::new(tool)
    .args(args)
    .arg(&elf_path)
    .stderr(Stdio::piped())
    .output()
    .unwrap_or_else(|e| panic!("failed to run {tool}: {e}"));
  assert!(
    output.status.success(),
    "{tool} compression failed: {}",
    String::from_utf8_lossy(&output.stderr),
  );

  let mut tmp = NamedTempFile::new().expect("failed to create temp file");
  let () = tmp
    .write_all(&output.stdout)
    .expect("failed to write compressed kernel");
  tmp
}


/// Test booting from a gzip-compressed kernel.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn boot_gz_kernel() {
  if !has_tool("gzip") {
    eprintln!("warning: gzip not found, skipping test");
    return;
  }
  let compressed = compress_kernel("gzip", &["-c"]);
  let output = Vm::new().kernel(compressed.path()).run_shell("true\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code for gzip kernel; stderr:\n{stderr}",
  );
}

/// Test booting from a bzip2-compressed kernel.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn boot_bz2_kernel() {
  if !has_tool("bzip2") {
    eprintln!("warning: bzip2 not found, skipping test");
    return;
  }
  let compressed = compress_kernel("bzip2", &["-c"]);
  let output = Vm::new().kernel(compressed.path()).run_shell("true\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code for bzip2 kernel; stderr:\n{stderr}",
  );
}

/// Test booting from a zstd-compressed kernel.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn boot_zstd_kernel() {
  if !has_tool("zstd") {
    eprintln!("warning: zstd not found, skipping test");
    return;
  }
  let compressed = compress_kernel("zstd", &["-c", "-q"]);
  let output = Vm::new().kernel(compressed.path()).run_shell("true\n");
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "unexpected exit code for zstd kernel; stderr:\n{stderr}",
  );
}

/// Verify that TCP connections through TSI require `--net`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn network_tcp_connection() {
  let listener = TcpListener::bind("127.0.0.1:0").expect("failed to bind TCP listener");
  let port = listener.local_addr().unwrap().port();

  // Without --net, TCP connect should fail.
  let py = format!(
    "import socket; s=socket.socket(); s.settimeout(2); \
     s.connect(('127.0.0.1',{port})); s.send(b'vmsh-tsi-test'); s.close()"
  );
  let output = Vm::new().run(&["/usr/bin/python3", "-c", &py]);
  assert_ne!(
    output.status.code(),
    Some(0),
    "TCP connect should fail without --net",
  );

  // With --net, TCP connect should succeed.
  let handle = spawn(move || {
    let () = listener.set_nonblocking(false).unwrap();
    let (mut conn, _addr) = listener.accept().expect("accept failed");
    let mut buf = [0u8; 256];
    let n = conn.read(&mut buf).expect("read failed");
    String::from_utf8_lossy(&buf[..n]).to_string()
  });

  let output = Vm::new().arg("--net").run(&["/usr/bin/python3", "-c", &py]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "guest TCP connect should succeed with --net; stderr:\n{stderr}",
  );

  let received = handle.join().expect("server thread panicked");
  assert_eq!(
    received, "vmsh-tsi-test",
    "host should receive data sent from guest via TSI, got: {received:?}",
  );
}

/// Verify that UNIX domain socket connections through TSI require
/// `--uds`.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn uds_connection() {
  let dir = TempDir::new().expect("failed to create temp dir");
  let sock_path = dir.path().join("test.sock");
  let sock_path_str = sock_path.to_str().unwrap().to_string();

  let listener = UnixListener::bind(&sock_path).expect("failed to bind unix socket");

  let py = format!(
    "import socket; s=socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); \
     s.connect('{sock_path_str}'); s.send(b'vmsh-uds-test'); s.close()"
  );

  let share_arg = format!("--share-rw={}", dir.path().display());
  // Without --uds, UDS connect should fail.
  let output = Vm::new()
    .arg(&share_arg)
    .run(&["/usr/bin/python3", "-c", &py]);
  assert_ne!(
    output.status.code(),
    Some(0),
    "UDS connect should fail without --uds",
  );

  // With --uds, UDS connect should succeed.
  let handle = spawn(move || {
    let (mut conn, _addr) = listener.accept().expect("accept failed");
    let mut buf = [0u8; 256];
    let n = conn.read(&mut buf).expect("read failed");
    String::from_utf8_lossy(&buf[..n]).to_string()
  });

  let output = Vm::new()
    .arg("--uds")
    .arg(&share_arg)
    .run(&["/usr/bin/python3", "-c", &py]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "guest UDS connect should succeed with --uds; stderr:\n{stderr}",
  );

  let received = handle.join().expect("server thread panicked");
  assert_eq!(
    received, "vmsh-uds-test",
    "host should receive data sent from guest via UDS TSI, got: {received:?}",
  );
}


/// Helper to create a fat `vmsh` binary with a kernel embedded.
fn embed_kernel(kernel: &Path, output: &Path) {
  let result = Command::new(env!("CARGO_BIN_EXE_vmsh"))
    .arg("embed")
    .arg(kernel)
    .arg("-o")
    .arg(output)
    .stderr(Stdio::piped())
    .output()
    .expect("failed to run vmsh embed");
  let stderr = String::from_utf8_lossy(&result.stderr);
  assert!(
    result.status.success(),
    "vmsh embed should succeed; stderr:\n{stderr}",
  );
}


/// Test embedding a kernel and booting the fat binary without a kernel
/// argument.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn embed_and_boot() {
  let kernel = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
  let dir = TempDir::new().expect("failed to create temp dir");
  let fat = dir.path().join("vmsh-fat");
  let () = embed_kernel(&kernel, &fat);

  let output = Vm::new().vmsh(&fat).run(&["/bin/echo", "embedded-ok"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "fat binary should boot with embedded kernel; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "embedded-ok\n",
    "stdout should be 'embedded-ok\\n', got: {stdout:?}",
  );
}

/// Check that a fat binary with an embedded kernel still accepts an
/// explicit kernel argument (which takes precedence).
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn embed_kernel_override() {
  let kernel = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
  let dir = TempDir::new().expect("failed to create temp dir");
  let fat = dir.path().join("vmsh-fat");
  let () = embed_kernel(&kernel, &fat);

  let output = Vm::new()
    .vmsh(&fat)
    .kernel(&kernel)
    .run(&["/bin/echo", "override-ok"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "explicit kernel should override embedded; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "override-ok\n",
    "stdout should be 'override-ok\\n', got: {stdout:?}",
  );
}

/// Make sure that re-embedding replaces the old kernel and still boots.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn embed_re_embed() {
  let kernel = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
  let dir = TempDir::new().expect("failed to create temp dir");
  let fat = dir.path().join("vmsh-fat");
  let () = embed_kernel(&kernel, &fat);

  let size_first = fs::metadata(&fat).unwrap().len();

  // Re-embed using the fat binary, writing to a new file (the running
  // binary cannot overwrite itself due to `ETXTBSY`).
  let fat2 = dir.path().join("vmsh-fat2");
  let result = Command::new(&fat)
    .arg("embed")
    .arg(&kernel)
    .arg("-o")
    .arg(&fat2)
    .stderr(Stdio::piped())
    .output()
    .expect("failed to run re-embed");
  let stderr = String::from_utf8_lossy(&result.stderr);
  assert!(
    result.status.success(),
    "re-embed should succeed; stderr:\n{stderr}"
  );

  let size_second = fs::metadata(&fat2).unwrap().len();
  assert_eq!(
    size_first, size_second,
    "re-embedding the same kernel should produce the same size ({size_first} vs {size_second})",
  );

  // Verify it still boots.
  let output = Vm::new().vmsh(&fat2).run(&["/bin/echo", "re-embed-ok"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "re-embedded binary should boot; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "re-embed-ok\n",
    "stdout should be 're-embed-ok\\n', got: {stdout:?}",
  );
}

/// Test that `vmsh embed kernel` (no `-o`) works by overwriting itself
/// via the copy & re-exec dance.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn embed_self_overwrite() {
  let kernel = PathBuf::from(env::var("VMSH_KERNEL").expect("VMSH_KERNEL must be set"));
  let dir = TempDir::new().expect("failed to create temp dir");
  let fat = dir.path().join("vmsh-fat");
  // Copy in a dedicated process: Linux rejects `execve()` with
  // `ETXTBSY` for as long as the file is open for writing, and children
  // forked by other test threads inherit a descriptor opened here until
  // they exec themselves, racing the spawn below.
  let status = Command::new("/bin/cp")
    .arg(env!("CARGO_BIN_EXE_vmsh"))
    .arg(&fat)
    .status()
    .expect("failed to copy vmsh");
  assert!(status.success(), "copying vmsh should succeed");

  // Embed without `-o` -- the binary should overwrite itself.
  let result = Command::new(&fat)
    .arg("embed")
    .arg(&kernel)
    .stderr(Stdio::piped())
    .output()
    .expect("failed to run vmsh embed");
  let stderr = String::from_utf8_lossy(&result.stderr);
  assert!(
    result.status.success(),
    "embed self-overwrite should succeed; stderr:\n{stderr}",
  );

  // Verify the fat binary boots with its embedded kernel.
  let output = Vm::new().vmsh(&fat).run(&["/bin/echo", "self-ok"]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "self-overwritten fat binary should boot; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(
    stdout, "self-ok\n",
    "stdout should be 'self-ok\\n', got: {stdout:?}",
  );
}

/// Verify that invoking `vmsh` without a kernel and without an embedded
/// kernel fails with a meaningful error.
#[test]
fn no_kernel_no_embed_errors() {
  let output = Command::new(env!("CARGO_BIN_EXE_vmsh"))
    .arg("--")
    .args(["/bin/true"])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .and_then(Child::wait_with_output)
    .expect("failed to run vmsh");
  assert_ne!(
    output.status.code(),
    Some(0),
    "vmsh without kernel should fail",
  );
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert!(
    stderr.contains("no kernel specified") || stderr.contains("no embedded kernel"),
    "error should mention missing kernel, got: {stderr:?}",
  );
}

/// Verify that the root filesystem is read-only by default.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn default_ro_root() {
  // We use the user's home directory because it would likely be
  // writable if it were not for our write-protection.
  let marker = home_dir()
    .unwrap()
    .join(format!("vmsh-tmp-test-{}", process::id()));
  let output = Vm::new().run(&["/bin/sh", "-c", &format!("touch {}", marker.display())]);
  assert_ne!(
    output.status.code(),
    Some(0),
    "touch should fail on read-only root; stdout:\n{}",
    String::from_utf8_lossy(&output.stdout),
  );
}

fn check_writable<F>(vm_mod: F, path: &Path)
where
  F: Fn(Vm) -> Vm,
{
  let output = vm_mod(Vm::new()).run(&[
    "/bin/sh",
    "-c",
    &format!(
      "echo -n ok > {target} && cat {target}",
      target = path.display()
    ),
  ]);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(
    output.status.code(),
    Some(0),
    "writing to cwd should succeed; stderr:\n{stderr}",
  );
  let stdout = String::from_utf8_lossy(&output.stdout);
  assert_eq!(stdout, "ok", "cwd file should be writable, got: {stdout:?}");

  // Verify the file appeared on the host.
  let host_content = fs::read_to_string(path).expect("file written by guest should exist on host");
  assert_eq!(host_content, "ok");

  let () = remove_file(path).unwrap();
}

/// Verify that the current working directory is writable by default.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn default_cwd_writable() {
  let dir = TempDir::new().expect("failed to create temp dir on host");
  let cwd = dir.path();
  let marker = cwd.join("test-cwd-file");
  let () = check_writable(|vm| vm.cwd(cwd), &marker);
}

/// Verify that `/tmp` is writable by default.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn default_tmp_writable() {
  let marker = temp_dir().join(format!("vmsh-tmp-test-{}", process::id()));
  let () = check_writable(identity, &marker);
}

/// Verify that `--share-rw` makes a path writable.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn share_rw_makes_path_writable() {
  let dir = TempDir::new().expect("failed to create temp dir on host");
  let dir = dir.path();
  let marker = dir.join("test-share-rw");
  let () = check_writable(
    |vm| vm.arg(&format!("--share-rw={}", dir.display())),
    &marker,
  );
}

/// Verify that `--share-rw /` restores full read-write access.
#[test]
#[ignore = "requires /dev/kvm present and VMSH_KERNEL set"]
fn share_rw_root_full_access() {
  let dir = TempDir::new().expect("failed to create temp dir on host");
  let marker = dir.path().join("test-share-rw-root");
  let () = check_writable(|vm| vm.arg("--share-rw=/"), &marker);
}
