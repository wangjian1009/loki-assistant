use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
    os::unix::fs::{FileExt, FileTypeExt},
    time::{Duration, Instant},
};

use super::Vault;
use serde::Serialize;

const FILE_LIMIT: usize = 64 * 1024 * 1024;
const OUTPUT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize)]
pub(crate) struct GpgPipe {
    pub read_fd: RawFd,
    pub write_fd: RawFd,
}

pub(crate) fn create_pipe() -> Result<GpgPipe, String> {
    let mut raw = [-1; 2];
    // pipe 成功后，两个描述符由当前进程独占。
    if unsafe { libc::pipe(raw.as_mut_ptr()) } != 0 {
        return Err("无法创建解密管道".into());
    }
    let [reader, writer] = raw.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    for fd in [&reader, &writer] {
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err("无法设置解密管道".into());
        }
    }
    Ok(GpgPipe {
        read_fd: reader.into_raw_fd(),
        write_fd: writer.into_raw_fd(),
    })
}

pub(crate) struct DecryptIo {
    ciphertext: File,
    plaintext: File,
}

impl DecryptIo {
    pub(crate) fn duplicate(ciphertext: RawFd, plaintext: RawFd) -> Result<Self, String> {
        let ciphertext = duplicate(ciphertext)?;
        if !ciphertext.metadata().is_ok_and(|meta| meta.is_file())
            || flags(&ciphertext)? & libc::O_ACCMODE != libc::O_RDONLY
        {
            return Err("密文输入必须是只读文件".into());
        }
        let plaintext = pipe_end(plaintext, libc::O_WRONLY)?;
        Ok(Self {
            ciphertext,
            plaintext,
        })
    }

    pub(crate) fn decrypt(mut self, password: &Vault) -> Result<(), String> {
        let ciphertext = read_ciphertext(&self.ciphertext)?;
        let plaintext = password.decrypt_document(ciphertext, FILE_LIMIT)?;
        write_plaintext(&mut self.plaintext, &plaintext)
            .map_err(|_| "无法将解密结果交给调用方".into())
    }
}

impl super::Password {
    pub(crate) fn decrypt_to_pipe(&self, request: DecryptIo) -> Result<(), String> {
        request.decrypt(&self.vault)
    }
}

pub(crate) fn plaintext_reader(fd: RawFd) -> Result<File, String> {
    pipe_end(fd, libc::O_RDONLY)
}

pub(crate) fn read_plaintext(reader: File) -> Result<Vec<u8>, String> {
    let mut plaintext = Vec::new();
    reader
        .take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut plaintext)
        .map_err(|_| "无法读取解密结果".to_owned())?;
    if plaintext.len() > FILE_LIMIT {
        return Err("解密后的文件超出大小限制".into());
    }
    Ok(plaintext)
}

fn duplicate(fd: RawFd) -> Result<File, String> {
    if fd < 0 {
        return Err("文件描述符无效".into());
    }
    // 只在复制期间借用。后续异步工作持有独立描述符。
    let fd = unsafe { BorrowedFd::borrow_raw(fd) };
    fd.try_clone_to_owned()
        .map(File::from)
        .map_err(|_| "文件描述符无效".into())
}

fn flags(file: &File) -> Result<i32, String> {
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err("无法检查文件描述符".into());
    }
    Ok(flags)
}

fn pipe_end(fd: RawFd, mode: i32) -> Result<File, String> {
    let file = duplicate(fd)?;
    if !file.metadata().is_ok_and(|meta| meta.file_type().is_fifo())
        || flags(&file)? & libc::O_ACCMODE != mode
    {
        return Err("明文只能通过管道传递".into());
    }
    Ok(file)
}

fn read_ciphertext(input: &File) -> Result<Vec<u8>, String> {
    let mut ciphertext = Vec::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let count = input
            .read_at(&mut buffer, ciphertext.len() as u64)
            .map_err(|_| "无法读取密文文件".to_owned())?;
        if count == 0 {
            return Ok(ciphertext);
        }
        if ciphertext.len() + count > FILE_LIMIT {
            return Err("密文文件超出大小限制".into());
        }
        ciphertext.extend_from_slice(&buffer[..count]);
    }
}

fn write_plaintext(output: &mut File, mut plaintext: &[u8]) -> io::Result<()> {
    let fd = output.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    without_sigpipe(|| {
        let deadline = Instant::now() + OUTPUT_TIMEOUT;
        while !plaintext.is_empty() {
            match output.write(plaintext) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => plaintext = &plaintext[count..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    let mut poll = libc::pollfd {
                        fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let ready =
                        unsafe { libc::poll(&mut poll, 1, remaining.as_millis().max(1) as i32) };
                    if ready == 0 {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    if ready < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })
}

/// 调用方可随时关闭管道。只屏蔽本线程此次写入产生的 SIGPIPE。
fn without_sigpipe(write: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut signal_set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    let mut previous = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // sigemptyset 和 pthread_sigmask 分别初始化输入集合和旧掩码。
    let status = unsafe {
        libc::sigemptyset(signal_set.as_mut_ptr());
        libc::sigaddset(signal_set.as_mut_ptr(), libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, signal_set.as_ptr(), previous.as_mut_ptr())
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let had_pending = sigpipe_pending();
    let result = write();
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
        && !had_pending
        && sigpipe_pending()
    {
        let mut received = 0;
        unsafe { libc::sigwait(signal_set.as_ptr(), &mut received) };
    }
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, previous.as_ptr(), std::ptr::null_mut()) };
    result
}

fn sigpipe_pending() -> bool {
    let mut pending = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    unsafe {
        libc::sigpending(pending.as_mut_ptr()) == 0
            && libc::sigismember(pending.as_ptr(), libc::SIGPIPE) == 1
    }
}
