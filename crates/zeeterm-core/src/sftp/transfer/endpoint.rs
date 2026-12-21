//! 传输的数据面（M3-1 第 3 节）：源和目标各是一个 [`FileEndpoint`]。
//!
//! 上传时 `source` 是本地文件、`target` 是远端文件；下载时反过来。这样**单文件传输
//! 逻辑（流水线、续传、尾部校验、收尾改名）只写一遍**，本地和远端对称；单测也能用
//! 内存替身（[`memory::MemoryEndpoint`]）造出断线、部分写这类真实网络里难复现的情况。
//!
//! 两端的差异都收在各自的实现里：
//! - 远端（[`RemoteEndpoint`]）：走 SFTP，用 `.zeeterm-part` 临时文件，收尾用
//!   `posix-rename` 或"先删后改名"（见 [`SftpChannel::rename`]）；
//! - 本地（[`LocalEndpoint`]）：走 `std::fs`（阻塞 IO 丢给 `spawn_blocking`），
//!   长路径加 `\\?\` 前缀，临时文件同样叫 `.zeeterm-part`。

use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crate::error::{reason_keys, Reason};
use crate::sftp::error::{from_io, SftpError};
use crate::sftp::local;
use crate::sftp::session::SftpChannel;

/// 传输里常用的 future 类型（trait 对象要用）。
pub type EndpointFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

use std::future::Future;

/// 临时文件后缀：`.zeeterm-part`（设计 2.3）。
pub const PART_SUFFIX: &str = ".zeeterm-part";

/// 临时文件名：`<目标>.<任务标识>.zeeterm-part`（标识为空时是旧写法 `<目标>.zeeterm-part`）。
/// 带上任务标识，别的任务和用户自己的同名文件都不会被当成这个任务的缓存。
pub fn part_name(target: &str, owner: &str) -> String {
    if owner.is_empty() {
        format!("{target}{PART_SUFFIX}")
    } else {
        format!("{target}.{owner}{PART_SUFFIX}")
    }
}

/// 一份文件的修改时间和权限（保留属性用；缺失是 `None`）。
pub type FileAttributesPair = (Option<u32>, Option<u32>);

/// 读端点（一个打开的文件，按偏移读）。
pub trait ReadAt: Send + Sync {
    fn read_at<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Vec<u8>, SftpError>>;
    fn close<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>>;
}

/// 写端点（一个打开的文件，按偏移写）。
pub trait WriteAt: Send + Sync {
    fn write_at<'a>(
        &'a self,
        offset: u64,
        data: Vec<u8>,
    ) -> EndpointFuture<'a, Result<(), SftpError>>;
    /// 刷盘（远端有 `fsync` 才刷）+ 关闭句柄。
    fn finish<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>>;
}

/// 一个文件的端点。
pub trait FileEndpoint: Send + Sync {
    /// 给日志/事件看的描述（本地路径或远端路径）。
    fn describe(&self) -> String;

    /// 源文件大小（拿不到就是 `None`）。
    fn size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>>;

    /// 这个文件现在还在不在。
    ///
    /// 为什么需要：`size()` 返回 `None` 有两种来源——文件不存在，或者服务器没回大小属性
    /// （SFTP 协议允许），调用方要靠这个区分。默认实现试着打开读：打得开就是在，`NotFound` 就是不在
    /// （别的错误原样返回）；真实端点都改用一次 stat，不占读句柄。
    fn exists<'a>(&'a self) -> EndpointFuture<'a, Result<bool, SftpError>> {
        Box::pin(async move {
            match self.open_read().await {
                Ok(reader) => {
                    let _ = reader.close().await;
                    Ok(true)
                }
                Err(SftpError::NotFound { .. }) => Ok(false),
                Err(err) => Err(err),
            }
        })
    }

    /// 打开读（返回 `Arc`：流水线要把同一个句柄分给多个并发读任务）。
    fn open_read<'a>(&'a self) -> EndpointFuture<'a, Result<Arc<dyn ReadAt>, SftpError>>;

    /// 打开写：`resume_len` 是已经有的字节数（0 = 从头写/截断）。
    fn open_write<'a>(
        &'a self,
        resume_len: u64,
    ) -> EndpointFuture<'a, Result<Arc<dyn WriteAt>, SftpError>>;

    /// 收尾：把临时文件改名成最终名字（成功才调）。`overwrite` 决定目标存在时要不要覆盖。
    fn commit<'a>(
        &'a self,
        total: u64,
        overwrite: bool,
    ) -> EndpointFuture<'a, Result<(), SftpError>>;

    /// 目标（最终文件）已存在时的大小。
    fn existing_size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>>;

    /// 目标已存在时的修改时间（冲突对话框要显示；拿不到就 `None`）。
    fn existing_mtime<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u32>, SftpError>> {
        Box::pin(async move { Ok(None) })
    }

    /// 删掉最终文件（"覆盖"之前清掉；不存在不算错）。
    fn remove_existing<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>>;

    /// 删掉临时文件（放弃续传 / 取消时用）。
    fn remove_partial<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>>;

    /// 临时文件已经有的长度（续传的起点）。
    fn partial_len<'a>(&'a self) -> EndpointFuture<'a, Result<u64, SftpError>>;

    /// 把临时文件截断到 `len`。
    ///
    /// 为什么需要：写是**一批一起发**的，某一批里失败的时候，后面的块可能已经写进去了
    /// ——"临时文件长度"就不再是"连续写好的前缀"。续传是按前缀续的，所以失败收尾时
    /// 要截回已确认的前缀，否则会在文件中间留一个洞。
    fn truncate_partial<'a>(&'a self, len: u64) -> EndpointFuture<'a, Result<(), SftpError>>;

    /// 读临时文件的一部分（续传前的对账；没有临时文件就 `None`）。
    fn read_partial<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Option<Vec<u8>>, SftpError>>;

    /// 保留属性：修改时间 / 权限（有就设，服务器不支持就算了）。
    fn set_attributes<'a>(
        &'a self,
        mtime: Option<u32>,
        permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>>;

    /// 源文件的修改时间 / 权限（上传本地文件、下载远端文件时都要读）。
    fn attributes<'a>(&'a self) -> EndpointFuture<'a, Result<FileAttributesPair, SftpError>>;

    /// 提交（临时文件改名成最终名字）之前：让落地的文件权限不比源文件宽。
    ///
    /// 只有 Unix 上的本地端点有事做（下载的新文件默认是 `0666 & !umask`，常见的 0664，会比远端的
    /// 0600 私钥宽；见 [`local::download_mode`]）。不管用户开没开「保留权限」都要做，所以不放在
    /// `set_attributes` 里。`source_permissions` 是源文件的权限位，拿不到就 `None`（按默认权限）。
    /// 其余端点默认什么也不做。
    fn prepare_commit<'a>(
        &'a self,
        source_permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        let _ = source_permissions;
        Box::pin(async { Ok(()) })
    }

    /// 打开临时文件（`open_write`）之前：告诉端点新建的文件按源文件的这个权限位创建。
    ///
    /// 只有远端端点有事做（上传 Unix 本地文件时，不告诉服务器权限，新文件就是服务器默认的 0644，
    /// 会比 0600 的私钥宽）；其余端点默认什么也不做。`None`（源没有 Unix 权限位，如 Windows）
    /// 保持原样，由服务器按默认处理。
    fn set_create_permissions(&self, source_permissions: Option<u32>) {
        let _ = source_permissions;
    }
}

/// 上传时远端临时文件的创建权限位：源的 rwx 九位，再补上属主写位。
///
/// 补写位的原因：源是只读的（0400 的私钥很常见）时，临时文件若也建成只读，断线后续传重新以写方式
/// 打开它就会被拒绝；补的这一位在收尾的 [`narrowed_upload_mode`] 里会被收回。
pub(crate) fn upload_create_mode(source_permissions: u32) -> u32 {
    (source_permissions & 0o777) | 0o200
}

/// 上传收尾：远端临时文件现有权限位 `current` 比源 `source` 宽的部分要收回，返回该设成的值；
/// 不需要改就是 `None`。只收窄、不放宽：服务器的 umask 比源更严时尊重服务器；
/// setuid / setgid / sticky 保持临时文件现有的（上传从不主动带这些位）。
///
/// 为什么还要收尾再改一次：创建时的属性服务器可能忽略，续传来的旧临时文件也是用默认权限建的。
pub(crate) fn narrowed_upload_mode(current: u32, source: u32) -> Option<u32> {
    let rwx = current & 0o777;
    let narrowed = rwx & (source & 0o777);
    (narrowed != rwx).then_some((current & 0o7000) | narrowed)
}

// ---------------------------------------------------------------------------
// 远端端点
// ---------------------------------------------------------------------------

/// 远端文件的端点（走 SFTP）。
pub struct RemoteEndpoint {
    channel: Arc<SftpChannel>,
    path: String,
    /// 任务标识：写进临时文件名，只认自己名字的临时文件。
    owner: String,
    /// 新建临时文件时带的权限位；[`NO_CREATE_MODE`] = 不带（服务器默认）。见 `set_create_permissions`。
    create_mode: AtomicU32,
}

/// `create_mode` 里“没有指定”的占位值（权限位最多 12 位，取不到这个值）。
const NO_CREATE_MODE: u32 = u32::MAX;

impl RemoteEndpoint {
    /// 一个全新的、不属于任何已有任务的端点（标识随机）。
    pub fn new(channel: Arc<SftpChannel>, path: impl Into<String>) -> Self {
        Self::with_owner(
            channel,
            path,
            uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
        )
    }

    /// 属于某个任务的端点：同一个任务重试 / 续传要用同一个标识，才找得到自己的临时文件。
    pub fn with_owner(
        channel: Arc<SftpChannel>,
        path: impl Into<String>,
        owner: impl Into<String>,
    ) -> Self {
        Self {
            channel,
            path: path.into(),
            owner: owner.into(),
            create_mode: AtomicU32::new(NO_CREATE_MODE),
        }
    }

    /// 新建临时文件时要带的权限位。
    fn create_mode(&self) -> Option<u32> {
        match self.create_mode.load(Ordering::SeqCst) {
            NO_CREATE_MODE => None,
            mode => Some(mode),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// 临时文件路径：`<目标>.<任务标识>.zeeterm-part`。
    pub fn part_path(&self) -> String {
        part_name(&self.path, &self.owner)
    }
}

fn remote_source_size(
    path: &str,
    attrs: &russh_sftp::protocol::FileAttributes,
) -> Result<Option<u64>, SftpError> {
    // `stat` 跟随链接，正常情况下不会再是链接；万一服务器回了链接本身的属性，它的大小是
    // 链接文本的长度，不能拿来当复制上限（会把文件截短），宁可拒绝。
    if attrs.is_symlink() {
        return Err(SftpError::InvalidInput(
            Reason::new(
                reason_keys::XFER_NOTE_SKIPPED_SYMLINK,
                format!("跳过符号链接：{path}"),
            )
            .with("path", path),
        ));
    }
    Ok(attrs.size)
}

impl FileEndpoint for RemoteEndpoint {
    fn describe(&self) -> String {
        self.path.clone()
    }

    fn size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>> {
        Box::pin(async move {
            // 跟随链接（`stat`）：`open_read` 读的是链接指向的内容，大小也必须按它算。
            match self.channel.stat(&self.path).await {
                Ok(attrs) => remote_source_size(&self.path, &attrs),
                Err(SftpError::NotFound { .. }) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn exists<'a>(&'a self) -> EndpointFuture<'a, Result<bool, SftpError>> {
        Box::pin(async move {
            // 和 `size()` 一样跟随链接（`open_read` 读的是链接指向的文件）。
            match self.channel.stat(&self.path).await {
                Ok(_) => Ok(true),
                Err(SftpError::NotFound { .. }) => Ok(false),
                Err(err) => Err(err),
            }
        })
    }

    fn open_read<'a>(&'a self) -> EndpointFuture<'a, Result<Arc<dyn ReadAt>, SftpError>> {
        Box::pin(async move {
            let handle = self.channel.open_read(&self.path).await?;
            Ok(Arc::new(RemoteReader {
                channel: Arc::clone(&self.channel),
                handle,
            }) as Arc<dyn ReadAt>)
        })
    }

    fn open_write<'a>(
        &'a self,
        resume_len: u64,
    ) -> EndpointFuture<'a, Result<Arc<dyn WriteAt>, SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            let mode = self.create_mode();
            let handle = if resume_len == 0 {
                self.channel
                    .open_write_truncate_with_mode(&part, mode)
                    .await?
            } else {
                self.channel
                    .open_write_resume_with_mode(&part, mode)
                    .await?
            };
            Ok(Arc::new(RemoteWriter {
                channel: Arc::clone(&self.channel),
                handle,
            }) as Arc<dyn WriteAt>)
        })
    }

    fn commit<'a>(
        &'a self,
        _total: u64,
        overwrite: bool,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            // 目标已存在且要覆盖：支持 posix-rename 的服务器一步就够；不支持时
            // `rename` 内部会先删目标（并把"中途失败"写进错误里）。
            self.channel
                .rename(&self.part_path(), &self.path, overwrite)
                .await
                .map(|_outcome| ())
        })
    }

    fn existing_size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>> {
        Box::pin(async move {
            match self.channel.lstat(&self.path).await {
                // `lstat` 成功即说明路径已存在；即使非标准服务器没填 `size` 也不能当作不存在而跳过冲突确认。
                Ok(attrs) => Ok(Some(attrs.size.unwrap_or(0))),
                Err(SftpError::NotFound { .. }) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn existing_mtime<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u32>, SftpError>> {
        Box::pin(async move {
            match self.channel.lstat(&self.path).await {
                Ok(attrs) => Ok(attrs.mtime),
                Err(SftpError::NotFound { .. }) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn remove_existing<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            match self.channel.remove_file(&self.path).await {
                Ok(()) | Err(SftpError::NotFound { .. }) => Ok(()),
                Err(err) => Err(err),
            }
        })
    }

    fn remove_partial<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            match self.channel.remove_file(&part).await {
                Ok(()) | Err(SftpError::NotFound { .. }) => Ok(()),
                Err(err) => Err(err),
            }
        })
    }

    fn partial_len<'a>(&'a self) -> EndpointFuture<'a, Result<u64, SftpError>> {
        Box::pin(async move {
            match self.channel.lstat(&self.part_path()).await {
                Ok(attrs) => Ok(attrs.size.unwrap_or(0)),
                Err(SftpError::NotFound { .. }) => Ok(0),
                Err(err) => Err(err),
            }
        })
    }

    fn truncate_partial<'a>(&'a self, len: u64) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move { self.channel.truncate(&self.part_path(), len).await })
    }

    fn read_partial<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Option<Vec<u8>>, SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            match self.channel.lstat(&part).await {
                Ok(attrs) if attrs.size.unwrap_or(0) >= offset + u64::from(len) => {}
                Ok(_) => return Ok(None),
                Err(SftpError::NotFound { .. }) => return Ok(None),
                Err(err) => return Err(err),
            }
            let handle = self.channel.open_read(&part).await?;
            let data = self.channel.read_at(&handle, offset, len).await;
            let _ = self.channel.close_handle(&handle).await;
            data.map(Some)
        })
    }

    fn set_create_permissions(&self, source_permissions: Option<u32>) {
        let mode = source_permissions.map_or(NO_CREATE_MODE, upload_create_mode);
        self.create_mode.store(mode, Ordering::SeqCst);
    }

    fn prepare_commit<'a>(
        &'a self,
        source_permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let Some(source) = source_permissions else {
                return Ok(());
            };
            let part = self.part_path();
            // 临时文件读不到属性（被删了、服务器不给）就交给后面的提交去报错，这里不替它报。
            let Some(current) = self
                .channel
                .lstat(&part)
                .await
                .ok()
                .and_then(|a| a.permissions)
            else {
                return Ok(());
            };
            if let Some(mode) = narrowed_upload_mode(current, source) {
                self.channel.set_permissions(&part, mode).await?;
            }
            Ok(())
        })
    }

    fn set_attributes<'a>(
        &'a self,
        mtime: Option<u32>,
        permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            if let Some(mtime) = mtime {
                self.channel.set_mtime(&self.path, mtime).await?;
            }
            if let Some(permissions) = permissions {
                self.channel
                    .set_permissions(&self.path, permissions & 0o7777)
                    .await?;
            }
            Ok(())
        })
    }

    fn attributes<'a>(&'a self) -> EndpointFuture<'a, Result<FileAttributesPair, SftpError>> {
        Box::pin(async move {
            let attrs = self.channel.lstat(&self.path).await?;
            Ok((attrs.mtime, attrs.permissions.map(|mode| mode & 0o7777)))
        })
    }
}

struct RemoteReader {
    channel: Arc<SftpChannel>,
    handle: String,
}

impl ReadAt for RemoteReader {
    fn read_at<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Vec<u8>, SftpError>> {
        Box::pin(async move { self.channel.read_at(&self.handle, offset, len).await })
    }

    fn close<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move { self.channel.close_handle(&self.handle).await })
    }
}

struct RemoteWriter {
    channel: Arc<SftpChannel>,
    handle: String,
}

impl WriteAt for RemoteWriter {
    fn write_at<'a>(
        &'a self,
        offset: u64,
        data: Vec<u8>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move { self.channel.write_at(&self.handle, offset, data).await })
    }

    fn finish<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            // fsync 有就用（服务器声明了才刷）；刷失败按失败处理——可能没落盘。
            // 但刷失败也要关句柄：Rust 对象释放不会发 SSH_FXP_CLOSE，漏关的句柄会一直占在
            // 复用的 SFTP 通道上。返回的是 fsync 的错误（先发生的），关闭失败不覆盖它。
            let flushed = self.channel.fsync(&self.handle).await;
            let closed = self.channel.close_handle(&self.handle).await;
            flushed?;
            closed
        })
    }
}

// ---------------------------------------------------------------------------
// 本地端点
// ---------------------------------------------------------------------------

/// 本地文件的端点（走 `std::fs`，阻塞 IO 在 `spawn_blocking` 里做）。
pub struct LocalEndpoint {
    path: PathBuf,
    /// 这个端点所属的任务标识：写进临时文件名，只认自己名字的临时文件。
    owner: String,
}

impl LocalEndpoint {
    /// 一个全新的、不属于任何已有任务的端点（owner 随机）。
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_owner(
            path,
            uuid::Uuid::new_v4().simple().to_string()[..12].to_owned(),
        )
    }

    /// 属于某个任务的端点：同一个任务重试 / 续传时要用同一个 `owner`，才找得到自己的临时文件。
    pub fn with_owner(path: impl Into<PathBuf>, owner: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            owner: owner.into(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 临时文件：`<名字>.<任务标识>.zeeterm-part`。带上任务标识，别的任务和用户自己的同名文件
    /// 都不会被当成这个任务的缓存。
    pub fn part_path(&self) -> PathBuf {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}", self.owner));
        name.push(PART_SUFFIX);
        match self.path.parent() {
            Some(parent) => parent.join(name),
            None => PathBuf::from(name),
        }
    }
}

impl FileEndpoint for LocalEndpoint {
    fn describe(&self) -> String {
        self.path.display().to_string()
    }

    fn size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>> {
        Box::pin(async move {
            match std::fs::metadata(local::long_path(&self.path)) {
                Ok(meta) => Ok(Some(meta.len())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(from_io(err, &self.path.display().to_string())),
            }
        })
    }

    fn exists<'a>(&'a self) -> EndpointFuture<'a, Result<bool, SftpError>> {
        Box::pin(async move {
            match std::fs::metadata(local::long_path(&self.path)) {
                Ok(_) => Ok(true),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(from_io(err, &self.path.display().to_string())),
            }
        })
    }

    fn open_read<'a>(&'a self) -> EndpointFuture<'a, Result<Arc<dyn ReadAt>, SftpError>> {
        Box::pin(async move {
            let path = local::long_path(&self.path);
            let display = self.path.display().to_string();
            let file = tokio::task::spawn_blocking(move || std::fs::File::open(path))
                .await
                .map_err(|err| {
                    SftpError::Internal(
                        Reason::new(
                            reason_keys::SFTP_TASK_LOCAL_READ,
                            format!("本地读任务没跑起来：{err}"),
                        )
                        .with("cause", &err),
                    )
                })?
                .map_err(|err| from_io(err, &display))?;
            Ok(Arc::new(LocalReader {
                file,
                path: self.path.clone(),
            }) as Arc<dyn ReadAt>)
        })
    }

    fn open_write<'a>(
        &'a self,
        resume_len: u64,
    ) -> EndpointFuture<'a, Result<Arc<dyn WriteAt>, SftpError>> {
        Box::pin(async move {
            local::ensure_parent(&self.path)?;
            let part = local::long_path(&self.part_path());
            let display = self.part_path().display().to_string();
            let file = tokio::task::spawn_blocking(move || {
                let mut options = std::fs::OpenOptions::new();
                options.write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    // 传输中的临时文件只有自己能读写：源文件权限要到收尾才知道对应成什么（见
                    // `prepare_commit`），之前不能先按默认的 0664 暴露给同组 / 其他用户。
                    options.mode(0o600);
                    // 临时文件名是可预测的：别人（在 /tmp 这类公共可写目录里）预先放一个同名软链接，
                    // 不能让下载把内容写到链接指向的文件里。
                    options.custom_flags(libc::O_NOFOLLOW);
                }
                #[cfg(unix)]
                if resume_len == 0 {
                    // 不续传：已有的临时文件（含软链接本身，remove 不会跟随）先删掉再独占创建；
                    // `O_EXCL` 遇到删除后又被换上的软链接也会失败，不会跟随。
                    match std::fs::remove_file(&part) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err),
                    }
                    options.create_new(true);
                } else {
                    options.create(true);
                }
                #[cfg(not(unix))]
                {
                    options.create(true);
                    if resume_len == 0 {
                        options.truncate(true);
                    }
                }
                options.open(part)
            })
            .await
            .map_err(|err| {
                SftpError::Internal(
                    Reason::new(
                        reason_keys::SFTP_TASK_LOCAL_WRITE,
                        format!("本地写任务没跑起来：{err}"),
                    )
                    .with("cause", &err),
                )
            })?
            .map_err(|err| from_io(err, &display))?;
            Ok(Arc::new(LocalWriter {
                file,
                path: self.part_path(),
            }) as Arc<dyn WriteAt>)
        })
    }

    fn commit<'a>(
        &'a self,
        _total: u64,
        overwrite: bool,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let part = local::long_path(&self.part_path());
            let final_path = self.path.clone();
            let target = local::long_path(&final_path);
            let display = final_path.display().to_string();
            tokio::task::spawn_blocking(move || {
                if overwrite {
                    // 原子替换：旧文件要么还在、要么已经是完整的新文件，中间不存在"删了旧的、
                    // 新的还没到位"的时刻。
                    local::replace_file(&part, &target)
                } else {
                    // 不覆盖：系统在目标已存在时报错（不是先检查再改名，没有空窗）。
                    // 注意 Windows 上 `std::fs::rename` 目标存在时会直接替换，不能用。
                    local::move_no_replace(&part, &target)
                }
            })
            .await
            .map_err(|err| {
                SftpError::Internal(
                    Reason::new(
                        reason_keys::SFTP_TASK_LOCAL_FINISH,
                        format!("本地收尾任务没跑起来：{err}"),
                    )
                    .with("cause", &err),
                )
            })?
            .map_err(|err| from_io(err, &display))
        })
    }

    fn existing_size<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u64>, SftpError>> {
        Box::pin(async move {
            match existing_target_meta(&self.path) {
                Ok(Some(meta)) => Ok(Some(meta.len())),
                Ok(None) => Ok(None),
                Err(err) => Err(from_io(err, &self.path.display().to_string())),
            }
        })
    }

    fn existing_mtime<'a>(&'a self) -> EndpointFuture<'a, Result<Option<u32>, SftpError>> {
        Box::pin(async move {
            match existing_target_meta(&self.path) {
                Ok(Some(meta)) => Ok(meta
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| u32::try_from(d.as_secs()).ok())),
                Ok(None) => Ok(None),
                Err(err) => Err(from_io(err, &self.path.display().to_string())),
            }
        })
    }

    fn remove_existing<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            match std::fs::remove_file(local::long_path(&self.path)) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(from_io(err, &self.path.display().to_string())),
            }
        })
    }

    fn remove_partial<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            match std::fs::remove_file(local::long_path(&part)) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(from_io(err, &part.display().to_string())),
            }
        })
    }

    fn partial_len<'a>(&'a self) -> EndpointFuture<'a, Result<u64, SftpError>> {
        Box::pin(async move {
            match std::fs::metadata(local::long_path(&self.part_path())) {
                Ok(meta) => Ok(meta.len()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
                Err(err) => Err(from_io(err, &self.part_path().display().to_string())),
            }
        })
    }

    fn truncate_partial<'a>(&'a self, len: u64) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            match std::fs::OpenOptions::new()
                .write(true)
                .open(local::long_path(&part))
            {
                Ok(file) => file
                    .set_len(len)
                    .map_err(|err| from_io(err, &part.display().to_string())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(from_io(err, &part.display().to_string())),
            }
        })
    }

    fn read_partial<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Option<Vec<u8>>, SftpError>> {
        Box::pin(async move {
            let part = self.part_path();
            let meta = match std::fs::metadata(local::long_path(&part)) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(from_io(err, &part.display().to_string())),
            };
            if meta.len() < offset + u64::from(len) {
                return Ok(None);
            }
            let long = local::long_path(&part);
            let display = part.display().to_string();
            let data = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
                let mut file = std::fs::File::open(long)?;
                file.seek(SeekFrom::Start(offset))?;
                let mut buf = vec![0u8; len as usize];
                let read = file.read(&mut buf)?;
                buf.truncate(read);
                Ok(buf)
            })
            .await
            .map_err(|err| {
                SftpError::Internal(
                    Reason::new(
                        reason_keys::SFTP_TASK_LOCAL_READ,
                        format!("本地读任务没跑起来：{err}"),
                    )
                    .with("cause", &err),
                )
            })?
            .map_err(|err| from_io(err, &display))?;
            Ok(Some(data))
        })
    }

    fn prepare_commit<'a>(
        &'a self,
        source_permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;

                let part = self.part_path();
                let display = part.display().to_string();
                let mode = local::download_mode(source_permissions, local::process_umask());
                // 用打开的句柄改权限（fchmod）而不是按路径：路径可能在这期间被换成软链接。
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&part)
                    .map_err(|err| from_io(err, &display))?;
                file.set_permissions(std::fs::Permissions::from_mode(mode))
                    .map_err(|err| from_io(err, &display))?;
            }
            #[cfg(not(unix))]
            let _ = source_permissions;
            Ok(())
        })
    }

    fn set_attributes<'a>(
        &'a self,
        mtime: Option<u32>,
        permissions: Option<u32>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            if let Some(mode) = permissions {
                let path = local::long_path(&self.path);
                let display = self.path.display().to_string();
                #[cfg(unix)]
                {
                    // 「保留权限」：和提交前一样的规则（不比远端宽、不比 umask 宽）。以前这里用
                    // `set_readonly(false)`，在 Unix 上它会把三组写权限全打开，反而把文件放宽。
                    let mode = local::download_mode(Some(mode), local::process_umask());
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                        .map_err(|err| from_io(err, &display))?;
                }
                // 权限位在 Windows 上只有"只读"这一位有意义；用 std 的权限接口。
                #[cfg(not(unix))]
                {
                    let readonly = mode & 0o200 == 0;
                    let meta = std::fs::metadata(&path).map_err(|err| from_io(err, &display))?;
                    let mut perms = meta.permissions();
                    perms.set_readonly(readonly);
                    std::fs::set_permissions(&path, perms).map_err(|err| from_io(err, &display))?;
                }
            }
            // 修改时间：Windows 上要用 SetFileTime，这里用 std 的 File::set_modified（Rust 1.75+）。
            if let Some(mtime) = mtime {
                let path = local::long_path(&self.path);
                let display = self.path.display().to_string();
                let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(mtime));
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .map_err(|err| from_io(err, &display))?;
                file.set_modified(time)
                    .map_err(|err| from_io(err, &display))?;
            }
            Ok(())
        })
    }

    fn attributes<'a>(&'a self) -> EndpointFuture<'a, Result<FileAttributesPair, SftpError>> {
        Box::pin(async move {
            let meta = std::fs::metadata(local::long_path(&self.path))
                .map_err(|err| from_io(err, &self.path.display().to_string()))?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs().min(u64::from(u32::MAX)) as u32);
            // Unix：给真实的权限位，「保留权限」才有意义（0600 的私钥不能被放宽成 0644，
            // 0755 的脚本不能丢执行位）。只取 `0o777`，不带 setuid / setgid / sticky：这些位
            // 带到另一台机器（上传）或另一个位置（复制）上会变成提权入口，而且很多 SFTP 服务器
            // 本来也会拒绝或忽略它们；`download_mode` 对落到本地的文件同样一律不带。
            #[cfg(unix)]
            let permissions = Some(meta.permissions().mode() & 0o777);
            // Windows 只有「只读」一位有意义：只读给 0o444，其余给 0o644（远端服务器会按 umask 处理）。
            #[cfg(not(unix))]
            let permissions = Some(if meta.permissions().readonly() {
                0o444
            } else {
                0o644
            });
            Ok((mtime, permissions))
        })
    }
}

/// 最终目标位置上"有没有东西"：**不跟随符号链接**判断，有就返回要展示的元数据。
///
/// 为什么：以前用跟随链接的 `metadata`，悬空符号链接（指向的文件不存在）被当成"不存在"，
/// 于是不走冲突流程、直接传；可是收尾的不覆盖改名发现这个名字已被占用（`AlreadyExists`），
/// 引擎又回到冲突检查，仍判"不存在"……反复空转。位置被占用就是被占用，链接本身也算：
/// 用户在冲突对话框里选覆盖时，删除和替换都作用在链接自己身上（`remove_file` / `rename` 不跟随），
/// 不会把内容写进链接指向的地方。
///
/// 链接能解析时展示它指向的文件的大小 / 时间（用户关心的是"那边现在是什么"）；悬空时只能展示链接自己的。
fn existing_target_meta(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    let path = local::long_path(path);
    let link_meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !link_meta.file_type().is_symlink() {
        return Ok(Some(link_meta));
    }
    match std::fs::metadata(&path) {
        Ok(meta) => Ok(Some(meta)),
        // 悬空链接 / 链接环：名字被占着，展示链接自己的元数据。
        Err(_) => Ok(Some(link_meta)),
    }
}

struct LocalReader {
    file: std::fs::File,
    path: PathBuf,
}

impl ReadAt for LocalReader {
    fn read_at<'a>(
        &'a self,
        offset: u64,
        len: u32,
    ) -> EndpointFuture<'a, Result<Vec<u8>, SftpError>> {
        Box::pin(async move { read_file_at(&self.file, &self.path, offset, len).await })
    }

    fn close<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move { Ok(()) })
    }
}

struct LocalWriter {
    file: std::fs::File,
    path: PathBuf,
}

impl WriteAt for LocalWriter {
    fn write_at<'a>(
        &'a self,
        offset: u64,
        data: Vec<u8>,
    ) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let path = self.path.display().to_string();
            let file = self.file.try_clone().map_err(|err| from_io(err, &path))?;
            let len = data.len();
            tokio::task::spawn_blocking(move || -> std::io::Result<usize> {
                write_file_at(&file, offset, &data)
            })
            .await
            .map_err(|err| {
                SftpError::Internal(
                    Reason::new(
                        reason_keys::SFTP_TASK_LOCAL_WRITE,
                        format!("本地写任务没跑起来：{err}"),
                    )
                    .with("cause", &err),
                )
            })?
            .map_err(|err| from_io(err, &path))?;
            let _ = len;
            Ok(())
        })
    }

    fn finish<'a>(&'a self) -> EndpointFuture<'a, Result<(), SftpError>> {
        Box::pin(async move {
            let path = self.path.display().to_string();
            let file = self.file.try_clone().map_err(|err| from_io(err, &path))?;
            tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                let mut file = file;
                file.flush()?;
                // Windows 上 sync_all 会把数据刷到盘（FlushFileBuffers）。
                file.sync_all()
            })
            .await
            .map_err(|err| {
                SftpError::Internal(
                    Reason::new(
                        reason_keys::SFTP_TASK_LOCAL_SYNC,
                        format!("本地刷盘任务没跑起来：{err}"),
                    )
                    .with("cause", &err),
                )
            })?
            .map_err(|err| from_io(err, &path))
        })
    }
}

/// 按偏移读本地文件（Windows 用 `seek_read`，不需要额外的锁）。
async fn read_file_at(
    file: &std::fs::File,
    path: &Path,
    offset: u64,
    len: u32,
) -> Result<Vec<u8>, SftpError> {
    let display = path.display().to_string();
    let file = file.try_clone().map_err(|err| from_io(err, &display))?;
    tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; len as usize];
        let read = read_at_impl(&file, offset, &mut buf)?;
        buf.truncate(read);
        Ok(buf)
    })
    .await
    .map_err(|err| {
        SftpError::Internal(
            Reason::new(
                reason_keys::SFTP_TASK_LOCAL_READ,
                format!("本地读任务没跑起来：{err}"),
            )
            .with("cause", &err),
        )
    })?
    .map_err(|err| from_io(err, &display))
}

#[cfg(windows)]
fn read_at_impl(file: &std::fs::File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
fn read_at_impl(file: &std::fs::File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    // pread：不移动共享的文件偏移，多个流水线读任务可以并发用同一个句柄。
    // 不能用 seek + read——try_clone 出来的句柄共享偏移，并发读会读到错位的数据。
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(not(any(windows, unix)))]
fn read_at_impl(file: &std::fs::File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    // 其它平台没有位置读：只能 seek + read，调用方必须保证同一句柄串行读。
    let mut file = file;
    file.seek(SeekFrom::Start(offset))?;
    file.read(buf)
}

#[cfg(windows)]
fn write_file_at(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    let mut written = 0;
    while written < data.len() {
        let n = file.seek_write(&data[written..], offset + written as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "写入 0 字节",
            ));
        }
        written += n;
    }
    Ok(written)
}

#[cfg(unix)]
fn write_file_at(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<usize> {
    // pwrite：和读一样，不碰共享的偏移。
    use std::os::unix::fs::FileExt;
    let mut written = 0;
    while written < data.len() {
        let n = file.write_at(&data[written..], offset + written as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "写入 0 字节",
            ));
        }
        written += n;
    }
    Ok(written)
}

#[cfg(not(any(windows, unix)))]
fn write_file_at(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<usize> {
    let mut file = file;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(data.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_source_size_never_uses_a_link_text_length() {
        let mut attrs = russh_sftp::protocol::FileAttributes {
            size: Some(11),
            permissions: Some(0o120777),
            ..Default::default()
        };
        assert!(matches!(
            remote_source_size("/link", &attrs),
            Err(SftpError::InvalidInput(_))
        ));
        attrs.permissions = Some(0o100644);
        attrs.size = Some(1024);
        assert_eq!(remote_source_size("/file", &attrs).unwrap(), Some(1024));
    }

    /// 0600 的私钥上传：临时文件按源权限创建，不会比源宽；只读源（0400）补上属主写位，续传才打得开。
    #[test]
    fn upload_creates_the_partial_file_no_wider_than_the_source() {
        assert_eq!(upload_create_mode(0o100600), 0o600);
        assert_eq!(upload_create_mode(0o755), 0o755);
        assert_eq!(upload_create_mode(0o400), 0o600);
        assert_eq!(upload_create_mode(0o000), 0o200);
        // 特殊位不带到服务器上。
        assert_eq!(upload_create_mode(0o4755), 0o755);
    }

    /// 收尾只收窄：旧版本留下的 0644 临时文件配 0600 的源要收回；已经不比源宽的不动。
    #[test]
    fn upload_commit_only_narrows_the_partial_file() {
        assert_eq!(narrowed_upload_mode(0o100644, 0o600), Some(0o600));
        assert_eq!(narrowed_upload_mode(0o100755, 0o640), Some(0o640));
        // 补的属主写位在只读源上要收回。
        assert_eq!(narrowed_upload_mode(0o100600, 0o400), Some(0o400));
        // 服务器 umask 比源更严：尊重服务器，不放宽。
        assert_eq!(narrowed_upload_mode(0o100600, 0o644), None);
        assert_eq!(narrowed_upload_mode(0o100644, 0o644), None);
        // 现有的特殊位保持，不凭空增减。
        assert_eq!(narrowed_upload_mode(0o101755, 0o700), Some(0o1700));
    }

    /// 流水线会对同一个读句柄并发读；Unix 上必须用 pread，不能共享 seek 偏移。
    #[tokio::test]
    async fn concurrent_positional_reads_do_not_share_a_file_offset() {
        let dir = crate::test_util::TestDir::new("endpoint-concurrent-read");
        let path = dir.join("source.bin");
        let data: Vec<u8> = (0..64 * 4096).map(|index| (index % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let endpoint = LocalEndpoint::new(&path);
        let reader = endpoint.open_read().await.unwrap();
        let mut set = tokio::task::JoinSet::new();
        for index in 0..64u64 {
            let reader = Arc::clone(&reader);
            set.spawn(async move {
                let chunk = reader.read_at(index * 4096, 4096).await.unwrap();
                (index, chunk)
            });
        }
        while let Some(joined) = set.join_next().await {
            let (index, chunk) = joined.unwrap();
            let start = index as usize * 4096;
            assert_eq!(chunk, &data[start..start + 4096], "第 {index} 块读错了");
        }
        reader.close().await.unwrap();
    }

    #[tokio::test]
    async fn local_endpoint_round_trips_through_a_part_file() {
        let dir = crate::test_util::TestDir::new("endpoint");
        let endpoint = LocalEndpoint::new(dir.join("target.bin"));

        assert_eq!(endpoint.existing_size().await.unwrap(), None);
        assert_eq!(endpoint.partial_len().await.unwrap(), 0);
        assert_eq!(endpoint.read_partial(0, 4).await.unwrap(), None);

        // 分两段写（第二段是"续传"）。
        {
            let writer = endpoint.open_write(0).await.unwrap();
            writer.write_at(0, b"hello ".to_vec()).await.unwrap();
            writer.finish().await.unwrap();
        }
        assert_eq!(endpoint.partial_len().await.unwrap(), 6);
        assert_eq!(
            endpoint.read_partial(0, 6).await.unwrap().as_deref(),
            Some(&b"hello "[..])
        );
        // 请求超出已传长度：拿不到（说明不能续传）。
        assert_eq!(endpoint.read_partial(0, 64).await.unwrap(), None);

        {
            let writer = endpoint.open_write(6).await.unwrap();
            writer.write_at(6, b"world".to_vec()).await.unwrap();
            writer.finish().await.unwrap();
        }
        endpoint.commit(11, true).await.unwrap();
        assert_eq!(endpoint.existing_size().await.unwrap(), Some(11));
        assert_eq!(
            std::fs::read(dir.join("target.bin")).unwrap(),
            b"hello world"
        );
        assert!(!endpoint.part_path().exists(), "临时文件应当被改名掉");
    }

    #[tokio::test]
    async fn local_endpoint_can_read_back_what_it_wrote() {
        let dir = crate::test_util::TestDir::new("endpoint-read");
        let path = dir.join("source.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        let endpoint = LocalEndpoint::new(&path);

        assert_eq!(endpoint.size().await.unwrap(), Some(10));
        let reader = endpoint.open_read().await.unwrap();
        assert_eq!(reader.read_at(3, 4).await.unwrap(), b"3456");
        assert_eq!(
            reader.read_at(8, 8).await.unwrap(),
            b"89",
            "读到尾就少给几字节"
        );
        reader.close().await.unwrap();

        // Unix 上读到的是文件真实的权限位（不再按「只读与否」合成），所以先把它设成确定值。
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let (mtime, permissions) = endpoint.attributes().await.unwrap();
        assert!(mtime.is_some(), "本地文件有修改时间");
        #[cfg(unix)]
        assert_eq!(permissions, Some(0o640));
        #[cfg(not(unix))]
        assert_eq!(permissions, Some(0o644));
    }

    /// W08：开了「保留权限」，上传 / 本地复制读到的源权限必须是真实值：
    /// 0600 的私钥不能被报成 0644，0755 的脚本不能丢执行位，特殊位不带出去。
    #[cfg(unix)]
    #[tokio::test]
    async fn local_attributes_report_the_real_unix_mode() {
        let dir = crate::test_util::TestDir::new("endpoint-real-mode");
        for (mode, expected) in [
            (0o600, 0o600),
            (0o755, 0o755),
            (0o400, 0o400),
            (0o664, 0o664),
            // setuid 不带（setgid / sticky 受文件系统和组成员限制，不在这里设）。
            (0o4755, 0o755),
        ] {
            let path = dir.join(format!("m{mode:o}"));
            std::fs::write(&path, b"x").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            if std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777 != mode {
                eprintln!("跳过 {mode:o}：这个文件系统不接受这组权限位");
                continue;
            }
            let (_, permissions) = LocalEndpoint::new(&path).attributes().await.unwrap();
            assert_eq!(permissions, Some(expected), "{mode:o}");
        }
    }

    /// W08：本地复制（或上传）开着「保留权限」的完整一步：读源权限 → 写到目标上。
    /// 目标权限 = 源权限收窄到 umask 允许的范围（私钥仍是 0600，脚本的属主执行位保住），
    /// 而不是被合成的 0644 覆盖。
    #[cfg(unix)]
    #[tokio::test]
    async fn preserving_permissions_keeps_private_and_executable_modes() {
        let dir = crate::test_util::TestDir::new("endpoint-preserve-mode");
        for source_mode in [0o600, 0o755, 0o700] {
            let from = dir.join(format!("from{source_mode:o}"));
            std::fs::write(&from, b"x").unwrap();
            std::fs::set_permissions(&from, std::fs::Permissions::from_mode(source_mode)).unwrap();
            let to = dir.join(format!("to{source_mode:o}"));
            std::fs::write(&to, b"x").unwrap();
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o666)).unwrap();

            let (_, permissions) = LocalEndpoint::new(&from).attributes().await.unwrap();
            LocalEndpoint::new(&to)
                .set_attributes(None, permissions)
                .await
                .unwrap();

            let got = std::fs::metadata(&to).unwrap().permissions().mode() & 0o7777;
            assert_eq!(
                got,
                local::download_mode(Some(source_mode), local::process_umask()),
                "{source_mode:o}"
            );
            // 不比源宽（私钥不会变成 0644）；属主执行位保住。
            assert_eq!(got & !source_mode, 0, "{source_mode:o} -> {got:o}");
            assert_eq!(
                got & 0o100,
                source_mode & 0o100,
                "{source_mode:o} -> {got:o}"
            );
        }
    }

    // ---- F04：本地覆盖是原子替换、临时文件认主、同目标互斥 ----

    async fn write_all_to(endpoint: &LocalEndpoint, data: &[u8]) {
        let writer = endpoint.open_write(0).await.unwrap();
        writer.write_at(0, data.to_vec()).await.unwrap();
        writer.finish().await.unwrap();
    }

    /// 收尾时改名失败（临时文件被别的程序独占着）：旧文件必须还在、内容没变。
    #[cfg(windows)]
    #[tokio::test]
    async fn a_failed_rename_at_commit_leaves_the_old_file_intact() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = crate::test_util::TestDir::new("commit-fail");
        let target = dir.join("keep.txt");
        std::fs::write(&target, b"OLD CONTENT").unwrap();
        let endpoint = LocalEndpoint::new(&target);
        write_all_to(&endpoint, b"NEW CONTENT!").await;

        // 独占着临时文件（不允许别人改名 / 删除），模拟杀毒软件、同步盘之类的占用。
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(endpoint.part_path())
            .unwrap();
        let result = endpoint.commit(12, true).await;
        assert!(result.is_err(), "临时文件被占着，改名应该失败");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"OLD CONTENT",
            "改名失败之后旧文件不能丢、不能变"
        );

        // 占用解除之后重试能成功，并且是整体替换。
        drop(hold);
        endpoint.commit(12, true).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW CONTENT!");
    }

    /// 用户自己恰好有一个叫 `<目标>.zeeterm-part` 的文件：不能当缓存截断、覆盖或改名掉。
    #[tokio::test]
    async fn a_users_own_zeeterm_part_file_is_never_touched() {
        let dir = crate::test_util::TestDir::new("user-part");
        let target = dir.join("report.txt");
        let users = dir.join("report.txt.zeeterm-part");
        std::fs::write(&users, b"USER DATA THAT MATTERS").unwrap();

        let endpoint = LocalEndpoint::new(&target);
        assert_eq!(
            endpoint.partial_len().await.unwrap(),
            0,
            "别人的文件不是我的临时文件，不能拿来续传"
        );
        write_all_to(&endpoint, b"downloaded").await;
        endpoint.commit(10, true).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"downloaded");
        assert_eq!(
            std::fs::read(&users).unwrap(),
            b"USER DATA THAT MATTERS",
            "用户自己的 .zeeterm-part 文件被动了"
        );

        // 中止（取消）时清理的也只能是自己的临时文件。
        let endpoint = LocalEndpoint::new(dir.join("other.bin"));
        write_all_to(&endpoint, b"x").await;
        endpoint.remove_partial().await.unwrap();
        assert!(users.exists());
    }

    /// 两个任务写同一个最终目标：各自的临时文件互不干扰。
    #[tokio::test]
    async fn two_tasks_for_one_target_do_not_share_a_part_file() {
        let dir = crate::test_util::TestDir::new("two-tasks");
        let target = dir.join("same.bin");
        let a = LocalEndpoint::new(&target);
        let b = LocalEndpoint::new(&target);
        write_all_to(&a, b"AAAA").await;
        write_all_to(&b, b"BBBBBB").await;
        assert_eq!(
            a.read_partial(0, 4).await.unwrap().as_deref(),
            Some(&b"AAAA"[..])
        );
        assert_eq!(
            b.read_partial(0, 6).await.unwrap().as_deref(),
            Some(&b"BBBBBB"[..])
        );
        assert_eq!(a.partial_len().await.unwrap(), 4);
        assert_eq!(b.partial_len().await.unwrap(), 6);
    }

    /// R-6b：不覆盖模式下收尾时目标位置冒出了一个同名文件：绝不能盖掉它，临时文件留着可续传。
    #[tokio::test]
    async fn commit_without_overwrite_never_replaces_a_file_that_appeared() {
        let dir = crate::test_util::TestDir::new("commit-no-overwrite");
        let target = dir.join("report.txt");
        let endpoint = LocalEndpoint::new(&target);
        write_all_to(&endpoint, b"DOWNLOADED").await;
        // 下载期间，用户（或别的程序）在目标位置建了一个同名文件。
        std::fs::write(&target, b"SOMEONE ELSES FILE").unwrap();

        let result = endpoint.commit(10, false).await;
        assert!(result.is_err(), "目标已存在，不覆盖模式必须失败");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"SOMEONE ELSES FILE",
            "那个文件被盖掉了"
        );
        assert_eq!(
            std::fs::read(endpoint.part_path()).unwrap(),
            b"DOWNLOADED",
            "临时文件要留着（可以续传 / 另存）"
        );
        // 目标不存在时不覆盖模式照常成功。
        std::fs::remove_file(&target).unwrap();
        endpoint.commit(10, false).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"DOWNLOADED");
    }

    /// 在 `link` 处造一个指向 `target` 的文件符号链接；平台 / 权限不允许（Windows 上没有创建
    /// 符号链接的权限）就返回 `false`，调用方跳过。
    fn make_file_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let result = std::os::windows::fs::symlink_file(target, link);
        match result {
            Ok(()) => true,
            Err(err) => {
                eprintln!("跳过：这里不能创建符号链接（{err}）");
                false
            }
        }
    }

    /// W13：目标位置是悬空符号链接。以前被当成"不存在"，提交时又报"已存在"，引擎在两者之间空转。
    /// 现在它算"位置被占用"：能走冲突流程；选覆盖 / 删除只作用在链接自己身上，绝不写穿到链接指向的地方。
    #[tokio::test]
    async fn a_dangling_symlink_at_the_target_counts_as_occupied() {
        let dir = crate::test_util::TestDir::new("dangling-link");
        let missing = dir.join("nowhere.txt");
        let target = dir.join("report.txt");
        if !make_file_symlink(&missing, &target) {
            return;
        }
        let endpoint = LocalEndpoint::new(&target);
        assert!(
            endpoint.existing_size().await.unwrap().is_some(),
            "悬空链接占着这个名字，不能判成不存在"
        );
        assert!(endpoint.existing_mtime().await.is_ok());

        // 不覆盖提交：明确报已存在，临时文件留着；且没有写穿链接。
        write_all_to(&endpoint, b"DOWNLOADED").await;
        let err = endpoint.commit(10, false).await.unwrap_err();
        assert!(matches!(err, SftpError::AlreadyExists { .. }), "{err:?}");
        assert!(!missing.exists(), "不能把内容写进链接指向的地方");
        assert!(endpoint.part_path().exists());

        // 用户选"覆盖"：先删最终名字（只删链接），再提交，得到普通文件。
        endpoint.remove_existing().await.unwrap();
        assert_eq!(endpoint.existing_size().await.unwrap(), None);
        endpoint.commit(10, false).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"DOWNLOADED");
        assert!(!std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!missing.exists());
    }

    /// W13：覆盖提交直接替换链接本身（rename 不跟随），内容不会落到链接指向的文件里。
    #[tokio::test]
    async fn overwriting_a_symlink_replaces_the_link_not_its_destination() {
        let dir = crate::test_util::TestDir::new("overwrite-link");
        let destination = dir.join("destination.txt");
        std::fs::write(&destination, b"UNTOUCHED").unwrap();
        let target = dir.join("report.txt");
        if !make_file_symlink(&destination, &target) {
            return;
        }
        let endpoint = LocalEndpoint::new(&target);
        // 能解析的链接：展示的是指向的文件的大小。
        assert_eq!(endpoint.existing_size().await.unwrap(), Some(9));
        write_all_to(&endpoint, b"NEW").await;
        endpoint.commit(3, true).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW");
        assert_eq!(std::fs::read(&destination).unwrap(), b"UNTOUCHED");
        assert!(!std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}
