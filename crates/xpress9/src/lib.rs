//! Xpress9 解码器的安全封装.
//!
//! C 参考实现来自 `vendor/xpress9`(`Hugoberry/xpress9-python`, MIT).
//! 每个 `Decoder` 持有独立的解码器状态(历史窗口), **同一个窗口内的 chunk 必须顺序解压**；
//! 不同窗口(多线程形态里的 group)之间相互独立, 可以并行.

use std::ffi::c_void;
use std::fmt;
use std::os::raw::c_int;
use std::ptr::NonNull;

/// C 侧 `XPRESS9_CONTEXT` 的布局(见 `Xpress9Wrapper.h`).
#[repr(C)]
struct Xpress9Context {
    decoder: *mut c_void,
    encoder: *mut c_void,
}

// edition 2024 起 `extern` 块必须显式 `unsafe`
unsafe extern "C" {
    fn Initialize() -> *mut Xpress9Context;
    fn Terminate(context: *mut Xpress9Context);
    fn Decompress(
        context: *mut Xpress9Context,
        compressed: *const u8,
        compressed_size: c_int,
        original: *mut u8,
        max_original_size: c_int,
    ) -> u32;
}

#[derive(Debug)]
pub enum Error {
    Init,
    /// 解压长度与期望不符(输入损坏或压缩格式不是 XPress9)
    Size { expected: usize, got: usize },
    /// 单个 chunk 超过 2GB, 超出 C 接口的 int 范围
    TooLarge(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Init => write!(f, "Xpress9 Initialize() 失败"),
            Error::Size { expected, got } => {
                write!(f, "Xpress9 解压长度不符: 期望 {expected}, 实际 {got}")
            }
            Error::TooLarge(n) => write!(f, "chunk 大小 {n} 超出 int 范围"),
        }
    }
}

impl std::error::Error for Error {}

pub struct Decoder {
    ctx: NonNull<Xpress9Context>,
}

// C 侧状态没有全局可变数据, 跨线程移动是安全的；但同一个 Decoder 不能被并发使用(故不实现 Sync).
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, Error> {
        let ptr = unsafe { Initialize() };
        NonNull::new(ptr).map(|ctx| Self { ctx }).ok_or(Error::Init)
    }

    /// 解一个 chunk.
    ///
    /// `compressed` 要包含 32 字节的 node 头(也就是 chunk 头里那个 `compressed` 大小的整块), 
    /// 与 `pbixray` 的用法一致.
    pub fn decompress(&mut self, compressed: &[u8], out_size: usize) -> Result<Vec<u8>, Error> {
        let in_len: c_int = compressed
            .len()
            .try_into()
            .map_err(|_| Error::TooLarge(compressed.len()))?;
        let out_len: c_int = out_size
            .try_into()
            .map_err(|_| Error::TooLarge(out_size))?;

        let mut out = vec![0u8; out_size];
        let produced = unsafe {
            Decompress(
                self.ctx.as_ptr(),
                compressed.as_ptr(),
                in_len,
                out.as_mut_ptr(),
                out_len,
            )
        };

        if produced as usize != out_size {
            return Err(Error::Size {
                expected: out_size,
                got: produced as usize,
            });
        }
        Ok(out)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { Terminate(self.ctx.as_ptr()) };
    }
}