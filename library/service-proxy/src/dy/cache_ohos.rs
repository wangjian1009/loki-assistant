use std::{
    ffi::{c_char, c_void},
    fs::File,
    io,
    os::fd::AsRawFd,
    path::Path,
    ptr::{NonNull, null_mut},
};

#[repr(C)]
struct MimeType {
    data: *mut c_char,
    size: usize,
}

#[link(name = "avimage_generator")]
unsafe extern "C" {
    fn OH_AVImageGenerator_Create() -> *mut c_void;
    fn OH_AVImageGenerator_SetFDSource(
        generator: *mut c_void,
        fd: i32,
        offset: i64,
        size: i64,
    ) -> i32;
    fn OH_AVImageGenerator_FetchFrameByTime(
        generator: *mut c_void,
        time_us: i64,
        mode: i32,
        pixel: *mut *mut c_void,
    ) -> i32;
    fn OH_AVImageGenerator_Release(generator: *mut c_void) -> i32;
}

#[link(name = "pixelmap")]
unsafe extern "C" {
    fn OH_PixelmapNative_Release(pixel: *mut c_void) -> i32;
}

#[link(name = "image_packer")]
unsafe extern "C" {
    fn OH_ImagePackerNative_Create(packer: *mut *mut c_void) -> i32;
    fn OH_ImagePackerNative_Release(packer: *mut c_void) -> i32;
    fn OH_PackingOptions_Create(options: *mut *mut c_void) -> i32;
    fn OH_PackingOptions_SetMimeType(options: *mut c_void, mime: *mut MimeType) -> i32;
    fn OH_PackingOptions_SetQuality(options: *mut c_void, quality: u32) -> i32;
    fn OH_PackingOptions_Release(options: *mut c_void) -> i32;
    fn OH_ImagePackerNative_PackToFileFromPixelmap(
        packer: *mut c_void,
        options: *mut c_void,
        pixel: *mut c_void,
        fd: i32,
    ) -> i32;
}

struct NativeResource(NonNull<c_void>, unsafe extern "C" fn(*mut c_void) -> i32);

impl NativeResource {
    fn new(
        pointer: *mut c_void,
        release: unsafe extern "C" fn(*mut c_void) -> i32,
    ) -> io::Result<Self> {
        Ok(Self(
            NonNull::new(pointer).ok_or_else(|| io::Error::other("无法创建系统媒体资源"))?,
            release,
        ))
    }

    fn pointer(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for NativeResource {
    fn drop(&mut self) {
        // 资源仅由当前线程持有，释放函数与其创建接口配对。
        unsafe { (self.1)(self.pointer()) };
    }
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("系统媒体错误 {code}")))
    }
}

pub(super) fn extract_thumbnail(source: &Path, target: &Path) -> io::Result<()> {
    let input = File::open(source)?;
    let size = i64::try_from(input.metadata()?.len()).map_err(|_| io::ErrorKind::InvalidData)?;
    let temporary =
        tempfile::NamedTempFile::new_in(target.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    // 文件描述符在处理期间保持打开，所有系统句柄均在调用线程上释放。
    unsafe {
        let generator =
            NativeResource::new(OH_AVImageGenerator_Create(), OH_AVImageGenerator_Release)?;
        check(OH_AVImageGenerator_SetFDSource(
            generator.pointer(),
            input.as_raw_fd(),
            0,
            size,
        ))?;
        let mut pixel = null_mut();
        const CLOSEST_SYNC: i32 = 2;
        check(OH_AVImageGenerator_FetchFrameByTime(
            generator.pointer(),
            0,
            CLOSEST_SYNC,
            &mut pixel,
        ))?;
        let pixel = NativeResource::new(pixel, OH_PixelmapNative_Release)?;
        let mut packer = null_mut();
        check(OH_ImagePackerNative_Create(&mut packer))?;
        let packer = NativeResource::new(packer, OH_ImagePackerNative_Release)?;
        let mut options = null_mut();
        check(OH_PackingOptions_Create(&mut options))?;
        let options = NativeResource::new(options, OH_PackingOptions_Release)?;
        let mut jpeg = *b"image/jpeg\0";
        let mut mime = MimeType {
            data: jpeg.as_mut_ptr().cast(),
            size: jpeg.len() - 1,
        };
        check(OH_PackingOptions_SetMimeType(options.pointer(), &mut mime))?;
        check(OH_PackingOptions_SetQuality(options.pointer(), 85))?;
        check(OH_ImagePackerNative_PackToFileFromPixelmap(
            packer.pointer(),
            options.pointer(),
            pixel.pointer(),
            temporary.as_file().as_raw_fd(),
        ))?;
    }
    temporary.persist(target)?;
    Ok(())
}
