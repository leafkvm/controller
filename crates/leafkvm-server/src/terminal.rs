// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! A channel-owned PTY. All transport framing and authentication live outside
//! this module. Output is private and bounded; losing the owner kills/reaps
//! the shell even if a read, write, or output send is blocked.
use std::ffi::OsString;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::sync::Arc;
use std::time::Duration;

use leafkvm_common::proto::{
    self, terminal_client_message::Msg as Client, terminal_server_message::Msg as Server,
};
use nix::pty::{openpty, Winsize};
use nix::unistd::{Uid, User};
use prost::Message as _;
use tokio::io::unix::AsyncFd;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Pty = Arc<AsyncFd<std::os::fd::OwnedFd>>;

pub async fn run(
    mut incoming: mpsc::Receiver<Vec<u8>>,
    outgoing: mpsc::Sender<Vec<u8>>,
    cancel: CancellationToken,
) {
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = async {
            let first = tokio::time::timeout(Duration::from_secs(15), incoming.recv()).await
                .map_err(|_| io::Error::other("terminal open timed out"))?
                .ok_or_else(|| io::Error::other("terminal channel closed before open"))?;
            let Some(Client::Open(size)) = decode(&first)? else {
                return Err(io::Error::other("first terminal message must be open"));
            };
            spawn(&size)
        } => result,
    };
    let (pty, mut child) = match result {
        Ok(pair) => pair,
        Err(error) => {
            tokio::select! {
                _ = cancel.cancelled() => {},
                _ = send(&outgoing, Server::Exit(proto::TerminalExit { exit_code: None, error: Some(error.to_string()) })) => {},
            }
            return;
        }
    };
    let mut status = None;
    let shell_exited = CancellationToken::new();
    let error = {
        let io = async {
            send(&outgoing, Server::Ready(proto::TerminalReady {})).await?;
            tokio::select! {
                result = read_output(&pty, &outgoing, &shell_exited) => result?,
                result = write_input(&pty, &mut incoming) => result?,
            }
            Ok::<(), io::Error>(())
        };
        tokio::pin!(io);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = &mut io => result.err(),
            result = child.wait() => {
                status = result.ok();
                // Like Dropbear, drain available output without waiting for EOF:
                // a background job may still hold the slave open. Keep the same
                // reader alive so a pending output send is not discarded.
                shell_exited.cancel();
                tokio::select! {
                    _ = cancel.cancelled() => None,
                    result = &mut io => result.err(),
                }
            }
        }
    };
    // Closing the master hangs up the foreground process group too.
    drop(pty);
    if status.is_none() {
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGHUP);
            }
        }
        status = match tokio::time::timeout(Duration::from_millis(100), child.wait()).await {
            Ok(Ok(status)) => Some(status),
            _ => {
                let _ = child.kill().await;
                child.wait().await.ok()
            }
        };
    }
    tokio::select! {
        _ = cancel.cancelled() => {},
        _ = send(&outgoing, Server::Exit(proto::TerminalExit {
            exit_code: status.and_then(|s| s.code()), error: error.map(|e| e.to_string()),
        })) => {},
    }
}

fn size(size: &proto::TerminalSize) -> io::Result<Winsize> {
    let rows = if size.rows == 0 { 24 } else { size.rows };
    let cols = if size.cols == 0 { 80 } else { size.cols };
    Ok(Winsize {
        ws_row: rows
            .try_into()
            .map_err(|_| io::Error::other("rows exceeds 65535"))?,
        ws_col: cols
            .try_into()
            .map_err(|_| io::Error::other("cols exceeds 65535"))?,
        ws_xpixel: 0,
        ws_ypixel: 0,
    })
}

fn spawn(initial: &proto::TerminalOpen) -> io::Result<(Pty, tokio::process::Child)> {
    let user = User::from_uid(Uid::effective())?
        .ok_or_else(|| io::Error::other("terminal account not found"))?;
    let shell = if user.shell.as_os_str().is_empty() {
        std::path::Path::new("/bin/sh")
    } else {
        &user.shell
    };
    if initial.executable.as_deref() == Some("")
        || (initial.executable.is_none() && !initial.args.is_empty())
    {
        return Err(io::Error::other(
            "terminal arguments require a nonempty executable",
        ));
    }
    let pty = openpty(
        Some(&size(&proto::TerminalSize {
            rows: initial.rows,
            cols: initial.cols,
        })?),
        None,
    )?;
    // Neither PTY end should leak into other concurrently spawned processes.
    for fd in [&pty.master, &pty.slave] {
        nix::fcntl::fcntl(
            fd,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        )?;
    }
    nix::fcntl::fcntl(
        &pty.master,
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )?;
    let master = Arc::new(AsyncFd::new(pty.master)?);
    let mut command = if let Some(executable) = &initial.executable {
        let mut command = Command::new(executable);
        command.args(&initial.args);
        command
    } else {
        let mut login_name = OsString::from("-");
        login_name.push(
            shell
                .file_name()
                .ok_or_else(|| io::Error::other("invalid account shell"))?,
        );
        let mut command = Command::new(shell);
        command.as_std_mut().arg0(login_name);
        command
    };
    command
        .env_clear()
        .env("HOME", &user.dir)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", shell)
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("TERM", "xterm-256color")
        .current_dir(&user.dir)
        .stdin(pty.slave.try_clone()?)
        .stdout(pty.slave.try_clone()?)
        .stderr(pty.slave)
        .kill_on_drop(true);
    // POSIX interactive sh sources ENV after the login profile. Only web
    // shells get this startup file; explicit executables retain direct argv.
    if initial.executable.is_none() {
        command.env("ENV", crate::files::kvmrc_path());
    }
    unsafe {
        command.pre_exec(|| {
            let parent = libc::getppid();
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0
                || libc::setsid() < 0
                || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::other("parent exited"));
            }
            Ok(())
        });
    }
    Ok((master, command.spawn()?))
}

fn decode(frame: &[u8]) -> io::Result<Option<Client>> {
    proto::TerminalClientMessage::decode(frame)
        .map(|m| m.msg)
        .map_err(io::Error::other)
}
async fn send(out: &mpsc::Sender<Vec<u8>>, msg: Server) -> io::Result<()> {
    out.send(proto::TerminalServerMessage { msg: Some(msg) }.encode_to_vec())
        .await
        .map_err(|_| io::Error::other("terminal channel closed"))
}
async fn read_output(
    pty: &Pty,
    outgoing: &mpsc::Sender<Vec<u8>>,
    shell_exited: &CancellationToken,
) -> io::Result<()> {
    let mut buf = [0u8; 4096];
    loop {
        let mut read = |fd: &std::os::fd::OwnedFd| {
            let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        };
        let result = if shell_exited.is_cancelled() {
            // Bypass readiness waiting during the final nonblocking drain.
            read(pty.get_ref())
        } else {
            let mut ready = tokio::select! {
                biased;
                _ = shell_exited.cancelled() => continue,
                ready = pty.readable() => ready?,
            };
            match ready.try_io(|fd| read(fd.get_ref())) {
                Ok(result) => result,
                Err(_) => continue,
            }
        };
        match result {
            Ok(0) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EIO) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
            Ok(n) => send(outgoing, Server::Output(buf[..n].to_vec())).await?,
        }
    }
}
async fn write_input(pty: &Pty, incoming: &mut mpsc::Receiver<Vec<u8>>) -> io::Result<()> {
    while let Some(frame) = incoming.recv().await {
        match decode(&frame)? {
            Some(Client::Input(bytes)) => {
                let mut offset = 0;
                while offset < bytes.len() {
                    let mut ready = pty.writable().await?;
                    match ready.try_io(|fd| {
                        let n = unsafe {
                            libc::write(
                                fd.as_raw_fd(),
                                bytes[offset..].as_ptr().cast(),
                                bytes.len() - offset,
                            )
                        };
                        if n < 0 {
                            Err(io::Error::last_os_error())
                        } else {
                            Ok(n as usize)
                        }
                    }) {
                        Err(_) => continue,
                        Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(Ok(n)) => offset += n,
                        Ok(Err(e)) => return Err(e),
                    }
                }
            }
            Some(Client::Resize(dimensions)) => {
                let dimensions = size(&dimensions)?;
                if unsafe { libc::ioctl(pty.as_raw_fd(), libc::TIOCSWINSZ, &dimensions) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            _ => return Err(io::Error::other("expected terminal input or resize")),
        }
    }
    Err(io::Error::other("terminal channel closed"))
}
