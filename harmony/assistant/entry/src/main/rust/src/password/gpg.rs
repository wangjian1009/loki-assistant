#[cfg(not(target_env = "ohos"))]
use std::{fs::File, io::Read};

const FILE_LIMIT: usize = 64 * 1024 * 1024;

#[cfg(not(target_env = "ohos"))]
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

#[cfg(target_env = "ohos")]
mod shared_memory {
    use std::{
        fs::{File, OpenOptions},
        os::fd::{AsRawFd, BorrowedFd, RawFd},
        os::unix::fs::FileExt,
        ptr::{self, NonNull},
    };

    use super::FILE_LIMIT;
    use crate::password::{Password, Vault};

    // linux/ashmem.h 定义的 HarmonyOS 共享内存接口。
    const SET_SIZE: libc::Ioctl = libc::_IOW::<libc::size_t>(0x77, 3);
    const GET_SIZE: libc::Ioctl = libc::_IO(0x77, 4);
    const SET_PROTECTION: libc::Ioctl = libc::_IOW::<libc::c_ulong>(0x77, 5);
    const GET_PROTECTION: libc::Ioctl = libc::_IO(0x77, 6);
    const READ_WRITE: i32 = libc::PROT_READ | libc::PROT_WRITE;
    const HEADER_SIZE: usize = size_of::<u32>();
    const OUTPUT_SIZE: usize = HEADER_SIZE + FILE_LIMIT;

    pub(crate) fn create_output() -> Result<File, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ashmem")
            .map_err(|_| "无法打开系统共享内存")?;
        if unsafe { libc::ioctl(file.as_raw_fd(), SET_SIZE, OUTPUT_SIZE) } < 0 {
            return Err("无法创建解密共享内存".into());
        }
        set_protection(&file, READ_WRITE)?;
        Ok(file)
    }

    pub(crate) fn read_output(output: File) -> Result<Vec<u8>, String> {
        check_output(&output, libc::PROT_READ)?;
        let mapping = Mapping::new(&output, libc::PROT_READ)?;
        // 读取写端封存的固定长度头，正文长度仍须校验。
        let header = unsafe { mapping.0.as_ptr().cast::<[u8; HEADER_SIZE]>().read() };
        let length = u32::from_be_bytes(header) as usize;
        if length > FILE_LIMIT {
            return Err("解密后的文件超出大小限制".into());
        }
        let mut plaintext = vec![0; length];
        unsafe {
            ptr::copy_nonoverlapping(
                mapping.0.as_ptr().add(HEADER_SIZE),
                plaintext.as_mut_ptr(),
                length,
            );
        }
        Ok(plaintext)
    }

    struct Mapping(NonNull<u8>);

    impl Mapping {
        fn new(file: &File, protection: i32) -> Result<Self, String> {
            let address = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    OUTPUT_SIZE,
                    protection,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            if address == libc::MAP_FAILED {
                return Err("无法映射解密共享内存".into());
            }
            let Some(address) = NonNull::new(address.cast()) else {
                unsafe { libc::munmap(address, OUTPUT_SIZE) };
                return Err("无法映射解密共享内存".into());
            };
            Ok(Self(address))
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            unsafe { libc::munmap(self.0.as_ptr().cast(), OUTPUT_SIZE) };
        }
    }

    fn check_output(file: &File, protection: i32) -> Result<(), String> {
        let fd = file.as_raw_fd();
        let size = unsafe { libc::ioctl(fd, GET_SIZE) };
        let current = unsafe { libc::ioctl(fd, GET_PROTECTION) };
        if size != OUTPUT_SIZE as i32 || current != protection {
            return Err("解密共享内存的大小或访问模式无效".into());
        }
        Ok(())
    }

    fn set_protection(file: &File, protection: i32) -> Result<(), String> {
        if unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                SET_PROTECTION,
                protection as libc::c_ulong,
            )
        } < 0
        {
            return Err("无法设置解密共享内存的访问模式".into());
        }
        Ok(())
    }

    pub(crate) struct DecryptIo {
        ciphertext: File,
        plaintext: File,
    }

    impl DecryptIo {
        pub(crate) fn duplicate(ciphertext: RawFd, plaintext: RawFd) -> Result<Self, String> {
            let ciphertext = duplicate(ciphertext)?;
            if !ciphertext.metadata().is_ok_and(|meta| meta.is_file())
                || access_mode(&ciphertext)? != libc::O_RDONLY
            {
                return Err("密文输入必须是只读文件".into());
            }
            let plaintext = duplicate(plaintext)?;
            check_output(&plaintext, READ_WRITE)?;
            Ok(Self {
                ciphertext,
                plaintext,
            })
        }

        fn decrypt(self, password: &Vault) -> Result<(), String> {
            let ciphertext = read_ciphertext(&self.ciphertext)?;
            let plaintext = password.decrypt_document(ciphertext, FILE_LIMIT)?;
            let mapping = Mapping::new(&self.plaintext, READ_WRITE)?;
            unsafe {
                let header = (plaintext.len() as u32).to_be_bytes();
                mapping.0.as_ptr().cast::<[u8; HEADER_SIZE]>().write(header);
                ptr::copy_nonoverlapping(
                    plaintext.as_ptr(),
                    mapping.0.as_ptr().add(HEADER_SIZE),
                    plaintext.len(),
                );
            }
            drop(mapping);
            set_protection(&self.plaintext, libc::PROT_READ)
        }
    }

    impl Password {
        pub(crate) fn decrypt_to_memory(&self, request: DecryptIo) -> Result<(), String> {
            request.decrypt(&self.vault)
        }
    }

    fn duplicate(fd: RawFd) -> Result<File, String> {
        if fd < 0 {
            return Err("文件描述符无效".into());
        }
        let fd = unsafe { BorrowedFd::borrow_raw(fd) };
        fd.try_clone_to_owned()
            .map(File::from)
            .map_err(|_| "文件描述符无效".into())
    }

    fn access_mode(file: &File) -> Result<i32, String> {
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err("无法检查文件描述符".into());
        }
        Ok(flags & libc::O_ACCMODE)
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
}

#[cfg(target_env = "ohos")]
pub(crate) use shared_memory::{DecryptIo, create_output, read_output};

#[cfg(not(target_env = "ohos"))]
pub(crate) fn create_pipe() -> Result<(File, File), String> {
    use std::os::fd::FromRawFd;

    let mut fds = [-1; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err("无法创建测试解密管道".into());
    }
    let [read, write] = fds.map(|fd| unsafe { File::from_raw_fd(fd) });
    Ok((read, write))
}
