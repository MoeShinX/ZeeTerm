//! ZMODEM 会话桥与传输执行器：接收（`sz`）与发送（`rz`）。
//!
//! 设计要点：
//! - 会话循环（SSH / Telnet / 串口）在空闲时把原始字节喂给 [`ZmodemBridge::feed_rx`]；
//! - 一旦检测到 `ZRQINIT` / `ZRINIT`，挂起进入 `WaitingForUser` 并通知界面弹窗选目录或文件；
//! - 用户确认后只在当前这一轮传输期间起一个工作线程跑 ZMODEM 协议和磁盘 I/O，
//!   出站字节走有界通道交给会话写端（自带背压，不堵会话循环）；
//! - 传输结束（`ZFIN`+`OO`、取消或出错）后把残留的后续字节（比如紧跟在 `OO` 后面的 shell 提示符）
//!   完整归还给会话循环，避免吞掉提示符。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use tokio::sync::{mpsc as tokio_mpsc, oneshot};

use super::detector::{DetectOutcome, ZmodemDetector};
use super::frame::{encode_subpacket, format_zfile_info, parse_zfile_info};
use super::frame::{
    FrameReader, FrameType, HeaderEncoding, ReadHeaderOutcome, ReadSubpacketOutcome, SubpacketEnd,
    ZHeader,
};

use super::frame::CAN_ABORT;
use super::frame::{CANFC32, CANFDX, CANOVIO, ESCCTL};
use super::sanitize::{available_disk_space, create_part_file, finalize_no_overwrite};
use super::{
    ZmodemConfig, ZmodemDirection, ZmodemError, ZmodemOutcome, ZmodemProgress,
    MAX_PROTOCOL_FILE_SIZE,
};

const MAX_WAIT_BUFFER: usize = 64 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const PROGRESS_STEP_BYTES: u64 = 64 * 1024;
const RX_POLL_WAIT: Duration = Duration::from_millis(100);
const OVER_AND_OUT_WAIT: Duration = Duration::from_millis(350);
const STALE_ZRINIT_GRACE: Duration = Duration::from_secs(2);
const DRAIN_BUF_CAP: usize = 256 * 1024;
const CHUNK_SIZE_STREAM: usize = 8192;
const CHUNK_SIZE_DEFAULT: usize = 4096;

/// 桥接层发给会话任务 / 界面的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZmodemBridgeEvent {
    Offer { direction: ZmodemDirection },
    Progress(ZmodemProgress),
    Finished(ZmodemOutcome),
}

/// 界面通过后端发给 ZMODEM 桥的控制命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZmodemCommand {
    AcceptReceive(PathBuf),
    AcceptSend(Vec<PathBuf>),
    Cancel,
}

/// `feed_rx` 返回给会话循环的动作。
#[derive(Debug, PartialEq, Eq)]
pub enum FeedAction {
    /// 空闲状态：这批字节正常送进终端，若识别出触发头还会带出 `offer`。
    Pass {
        bytes: Vec<u8>,
        offer: Option<ZmodemDirection>,
    },
    /// ZMODEM 正在等待用户或传输中：来向字节已由 ZMODEM 接管，不进终端。
    Consumed,
}

/// 工作线程结束时返回给会话循环的收尾包。
#[derive(Debug)]
pub struct WorkerDone {
    pub outcome: ZmodemOutcome,
    /// `ZFIN`/`OO` 或中止之后紧跟着到达的普通终端字节（例如 shell 提示符）。
    pub leftover: Vec<u8>,
}

enum State {
    Idle,
    WaitingForUser {
        direction: ZmodemDirection,
        remote_header: ZHeader,
        buffered_rx: Vec<u8>,
    },
    Transferring {
        cancel: Arc<AtomicBool>,
        rx_tx: mpsc::Sender<Vec<u8>>,
    },
}

/// 会话级 ZMODEM 控制器：由 SSH / Telnet / 串口会话循环持有。
pub struct ZmodemBridge {
    config: ZmodemConfig,
    detector: ZmodemDetector,
    state: State,
    out_tx: tokio_mpsc::Sender<Vec<u8>>,
    events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
}

impl ZmodemBridge {
    pub fn new(
        config: ZmodemConfig,
        out_tx: tokio_mpsc::Sender<Vec<u8>>,
        events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
    ) -> Self {
        Self {
            config,
            detector: ZmodemDetector::new(),
            state: State::Idle,
            out_tx,
            events_tx,
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// 处理刚从远端收到的原始字节。
    pub fn feed_rx(&mut self, bytes: Vec<u8>) -> FeedAction {
        if bytes.is_empty() {
            return if self.is_active() {
                FeedAction::Consumed
            } else {
                FeedAction::Pass {
                    bytes,
                    offer: None,
                }
            };
        }

        match &mut self.state {
            State::Idle => match self.detector.feed(bytes) {
                DetectOutcome::Pass(pass) => FeedAction::Pass {
                    bytes: pass,
                    offer: None,
                },
                DetectOutcome::Triggered {
                    pass_through,
                    direction,
                    header,
                    trailing,
                    ..
                } => {
                    let mut buffered_rx = Vec::new();
                    if trailing.len() <= MAX_WAIT_BUFFER {
                        buffered_rx = trailing;
                    }
                    self.state = State::WaitingForUser {
                        direction,
                        remote_header: header,
                        buffered_rx,
                    };
                    let _ = self.events_tx.send(ZmodemBridgeEvent::Offer { direction });
                    FeedAction::Pass {
                        bytes: pass_through,
                        offer: Some(direction),
                    }
                }
            },
            State::WaitingForUser {
                direction,
                buffered_rx,
                ..
            } => {
                // 等待用户选文件/目录时，如果远端发了连续 5 个 CAN，提前结束等待。
                if contains_five_cans(&bytes) {
                    let dir = *direction;
                    self.state = State::Idle;
                    self.detector.reset();
                    let ev =
                        ZmodemBridgeEvent::Finished(ZmodemOutcome::Cancelled { direction: dir });
                    let _ = self.events_tx.send(ev);
                    return FeedAction::Consumed;
                }
                if buffered_rx.len() + bytes.len() <= MAX_WAIT_BUFFER {
                    buffered_rx.extend_from_slice(&bytes);
                }
                FeedAction::Consumed
            }
            State::Transferring { rx_tx, .. } => {
                let _ = rx_tx.send(bytes);
                FeedAction::Consumed
            }
        }
    }

    /// 处理界面发来的 ZMODEM 控制命令。
    /// 若返回了 `oneshot::Receiver<WorkerDone>`，调用方应在 `select!` 中监听它并在完成时调用 [`Self::finish_worker`]。
    pub fn handle_command(&mut self, cmd: ZmodemCommand) -> Option<oneshot::Receiver<WorkerDone>> {
        match cmd {
            ZmodemCommand::AcceptReceive(dir) => {
                let State::WaitingForUser {
                    direction: ZmodemDirection::Receive,
                    buffered_rx,
                    ..
                } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return None;
                };
                Some(self.spawn_worker(WorkerTask::Receive { dir, buffered_rx }))
            }
            ZmodemCommand::AcceptSend(files) => {
                let State::WaitingForUser {
                    direction: ZmodemDirection::Send,
                    remote_header,
                    buffered_rx,
                } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return None;
                };
                if files.is_empty() {
                    let _ = self.out_tx.try_send(CAN_ABORT.to_vec());
                    let cancelled = ZmodemOutcome::Cancelled {
                        direction: ZmodemDirection::Send,
                    };
                    let _ = self.events_tx.send(ZmodemBridgeEvent::Finished(cancelled));
                    return None;
                }
                Some(self.spawn_worker(WorkerTask::Send {
                    files,
                    remote_header,
                    buffered_rx,
                }))
            }
            ZmodemCommand::Cancel => {
                self.cancel();
                None
            }
        }
    }

    /// 取消当前等待或进行中的 ZMODEM 传输。
    pub fn cancel(&mut self) {
        match &self.state {
            State::Idle => {}
            State::WaitingForUser { direction, .. } => {
                let dir = *direction;
                self.state = State::Idle;
                self.detector.reset();
                let _ = self.out_tx.try_send(CAN_ABORT.to_vec());
                let cancelled = ZmodemOutcome::Cancelled { direction: dir };
                let _ = self.events_tx.send(ZmodemBridgeEvent::Finished(cancelled));
            }
            State::Transferring { cancel, .. } => {
                cancel.store(true, Ordering::Release);
            }
        }
    }

    /// 关闭会话时中止任何挂起的 ZMODEM 传输（不写对端，仅通知工作线程尽快清理临时文件并退出）。
    pub fn shutdown(&mut self) {
        match &self.state {
            State::Idle => {}
            State::WaitingForUser { .. } => {
                self.state = State::Idle;
                self.detector.reset();
            }
            State::Transferring { cancel, .. } => {
                cancel.store(true, Ordering::Release);
            }
        }
    }

    /// 工作线程结束后收尾：切回空闲并归还剩余字节（同时发 `Finished` 事件）。
    pub fn finish_worker(&mut self, done: WorkerDone) -> Vec<u8> {
        self.state = State::Idle;
        self.detector.reset();
        let _ = self
            .events_tx
            .send(ZmodemBridgeEvent::Finished(done.outcome));
        done.leftover
    }

    fn spawn_worker(&mut self, task: WorkerTask) -> oneshot::Receiver<WorkerDone> {
        let direction = match &task {
            WorkerTask::Receive { .. } => ZmodemDirection::Receive,
            WorkerTask::Send { .. } => ZmodemDirection::Send,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (rx_tx, rx_rx) = mpsc::channel::<Vec<u8>>();
        let (done_tx, done_rx) = oneshot::channel();
        self.state = State::Transferring {
            cancel: Arc::clone(&cancel),
            rx_tx,
        };

        let config = self.config.clone();
        let out_tx = self.out_tx.clone();
        let events_tx = self.events_tx.clone();
        let builder = std::thread::Builder::new().name("zeeterm-zmodem".to_owned());
        let spawned = builder.spawn(move || {
            let io = WorkerIo {
                rx_rx,
                out_tx,
                events_tx,
                cancel,
                config,
                reader: FrameReader::new(),
                started_at: Instant::now(),
                last_progress_at: Instant::now() - PROGRESS_INTERVAL,
                last_progress_bytes: 0,
            };
            let done = match task {
                WorkerTask::Receive { dir, buffered_rx } => run_receiver(io, dir, buffered_rx),
                WorkerTask::Send {
                    files,
                    remote_header,
                    buffered_rx,
                } => run_sender(io, files, remote_header, buffered_rx),
            };
            let _ = done_tx.send(done);
        });
        if let Err(err) = spawned {
            self.state = State::Idle;
            self.detector.reset();
            let _ = self.out_tx.try_send(CAN_ABORT.to_vec());
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(WorkerDone {
                outcome: ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::WorkerStartFailed {
                        detail: err.to_string(),
                    },
                },
                leftover: Vec::new(),
            });
            return err_rx;
        }
        done_rx
    }
}

enum WorkerTask {
    Receive {
        dir: PathBuf,
        buffered_rx: Vec<u8>,
    },
    Send {
        files: Vec<PathBuf>,
        remote_header: ZHeader,
        buffered_rx: Vec<u8>,
    },
}

struct WorkerIo {
    rx_rx: mpsc::Receiver<Vec<u8>>,
    out_tx: tokio_mpsc::Sender<Vec<u8>>,
    events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
    cancel: Arc<AtomicBool>,
    config: ZmodemConfig,
    reader: FrameReader,
    started_at: Instant,
    last_progress_at: Instant,
    last_progress_bytes: u64,
}

impl WorkerIo {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn remaining_total(&self) -> Option<Duration> {
        let elapsed = self.started_at.elapsed();
        if elapsed >= self.config.total_timeout {
            None
        } else {
            Some(self.config.total_timeout - elapsed)
        }
    }

    fn send_bytes(&self, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return true;
        }
        self.out_tx.blocking_send(bytes).is_ok()
    }

    fn send_abort(&self) {
        let _ = self.out_tx.try_send(CAN_ABORT.to_vec());
    }

    fn drain_nonblocking(&mut self) {
        while self.reader.buf_len() < DRAIN_BUF_CAP {
            match self.rx_rx.try_recv() {
                Ok(chunk) => self.reader.push(&chunk),
                Err(_) => break,
            }
        }
    }

    fn read_header(&mut self, timeout: Duration) -> Result<(HeaderEncoding, ZHeader), ReadStop> {
        let Some(total_rem) = self.remaining_total() else {
            return Err(ReadStop::TotalTimeout);
        };
        let effective = timeout.min(total_rem);
        let deadline = Instant::now() + effective;
        loop {
            if self.is_cancelled() {
                return Err(ReadStop::Cancelled);
            }
            if self.remaining_total().is_none() {
                return Err(ReadStop::TotalTimeout);
            }
            self.drain_nonblocking();
            match self.reader.try_read_header() {
                ReadHeaderOutcome::Header(enc, hdr) => return Ok((enc, hdr)),
                ReadHeaderOutcome::Abort => return Err(ReadStop::RemoteAbort),
                ReadHeaderOutcome::BadCrc => return Err(ReadStop::BadCrc),
                ReadHeaderOutcome::NeedMore => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return if self.remaining_total().is_none() {
                    Err(ReadStop::TotalTimeout)
                } else {
                    Err(ReadStop::Timeout)
                };
            }
            let wait = (deadline - now).min(RX_POLL_WAIT);
            match self.rx_rx.recv_timeout(wait) {
                Ok(chunk) => self.reader.push(&chunk),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ReadStop::Disconnected),
            }
        }
    }

    fn read_subpacket(
        &mut self,
        use_crc32: bool,
        timeout: Duration,
    ) -> Result<(Vec<u8>, SubpacketEnd), ReadStop> {
        let Some(total_rem) = self.remaining_total() else {
            return Err(ReadStop::TotalTimeout);
        };
        let effective = timeout.min(total_rem);
        let deadline = Instant::now() + effective;
        loop {
            if self.is_cancelled() {
                return Err(ReadStop::Cancelled);
            }
            if self.remaining_total().is_none() {
                return Err(ReadStop::TotalTimeout);
            }
            self.drain_nonblocking();
            match self.reader.try_read_subpacket(use_crc32) {
                ReadSubpacketOutcome::Subpacket { data, end } => return Ok((data, end)),
                ReadSubpacketOutcome::Abort => return Err(ReadStop::RemoteAbort),
                ReadSubpacketOutcome::BadCrc => return Err(ReadStop::BadCrc),
                ReadSubpacketOutcome::NeedMore => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return if self.remaining_total().is_none() {
                    Err(ReadStop::TotalTimeout)
                } else {
                    Err(ReadStop::Timeout)
                };
            }
            let wait = (deadline - now).min(RX_POLL_WAIT);
            match self.rx_rx.recv_timeout(wait) {
                Ok(chunk) => self.reader.push(&chunk),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ReadStop::Disconnected),
            }
        }
    }

    fn emit_progress(&mut self, progress: ZmodemProgress, force: bool) {
        let now = Instant::now();
        let advanced = progress
            .transferred
            .saturating_sub(self.last_progress_bytes);
        if !force
            && now.duration_since(self.last_progress_at) < PROGRESS_INTERVAL
            && advanced < PROGRESS_STEP_BYTES
        {
            return;
        }
        self.last_progress_at = now;
        self.last_progress_bytes = progress.transferred;
        let _ = self.events_tx.send(ZmodemBridgeEvent::Progress(progress));
    }

    fn finish_with_leftover(&mut self, outcome: ZmodemOutcome) -> WorkerDone {
        while let Ok(chunk) = self.rx_rx.try_recv() {
            self.reader.push(&chunk);
        }
        WorkerDone {
            outcome,
            leftover: self.reader.take_remaining(),
        }
    }
}

#[derive(Debug)]
enum ReadStop {
    Cancelled,
    RemoteAbort,
    BadCrc,
    Timeout,
    TotalTimeout,
    Disconnected,
}

struct OpenPart {
    file: File,
    part_path: PathBuf,
    name: String,
    expected_size: Option<u64>,
    pos: u64,
    started_at: Instant,
}

impl OpenPart {
    fn cleanup(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.part_path);
    }
}

fn run_receiver(mut io: WorkerIo, dir: PathBuf, buffered_rx: Vec<u8>) -> WorkerDone {
    io.reader.push(&buffered_rx);
    let direction = ZmodemDirection::Receive;

    let zrinit_flags = CANFDX | CANOVIO | CANFC32 | if io.config.esc_ctl { ESCCTL } else { 0 };
    let zrinit = ZHeader::zrinit(zrinit_flags, 0);

    if !io.send_bytes(zrinit.encode_hex()) {
        return io.finish_with_leftover(ZmodemOutcome::Failed {
            direction,
            error: ZmodemError::WriteFailed,
        });
    }

    let mut files_done = 0usize;
    let mut total_transferred_all = 0u64;
    let mut total_files_hint = 1usize;
    let mut current: Option<OpenPart> = None;
    let mut retries = 0usize;
    let mut remote_esc_ctl = io.config.esc_ctl;

    loop {
        if io.is_cancelled() {
            if let Some(part) = current.take() {
                part.cleanup();
            }
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
        }
        if io.remaining_total().is_none() {
            if let Some(part) = current.take() {
                part.cleanup();
            }
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::TotalTimeout,
            });
        }

        let (enc, hdr) = match io.read_header(io.config.header_timeout) {
            Ok(pair) => pair,
            Err(ReadStop::Cancelled) => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            Err(ReadStop::RemoteAbort) => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            Err(ReadStop::TotalTimeout) => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::TotalTimeout,
                });
            }
            Err(ReadStop::BadCrc | ReadStop::Timeout) => {
                retries += 1;
                if retries > io.config.max_retries {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TooManyRetries,
                    });
                }
                let reply = match &current {
                    Some(part) => ZHeader::with_pos(FrameType::Zrpos, part.pos as u32),
                    None => zrinit,
                };
                if !io.send_bytes(reply.encode_hex()) {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::WriteFailed,
                    });
                }
                continue;
            }
            Err(ReadStop::Disconnected) => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::Disconnected,
                });
            }
        };

        let use_crc32 = enc == HeaderEncoding::Bin32;
        match hdr.kind {
            FrameType::Zrqinit => {
                // 远端重试的 ZRQINIT 计入重试上限，防止远端无限发 ZRQINIT 拖死会话。
                retries += 1;
                if retries > io.config.max_retries {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TooManyRetries,
                    });
                }
                if current.is_none() && !io.send_bytes(zrinit.encode_hex()) {
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::WriteFailed,
                    });
                }
            }
            FrameType::Zsinit => {
                // 读出 attention 字符串并应答 ZACK(0)；重复 ZSINIT 计入重试次数防死循环。
                retries += 1;
                if retries > io.config.max_retries {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TooManyRetries,
                    });
                }
                if (hdr.zrinit_flags() & ESCCTL) != 0 {
                    remote_esc_ctl = true;
                }
                let _ = remote_esc_ctl;
                match io.read_subpacket(use_crc32, io.config.header_timeout) {
                    Ok(_) => {
                        if !io.send_bytes(ZHeader::with_pos(FrameType::Zack, 0).encode_hex()) {
                            if let Some(part) = current.take() {
                                part.cleanup();
                            }
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::WriteFailed,
                            });
                        }
                    }
                    Err(ReadStop::Cancelled | ReadStop::RemoteAbort) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                    }
                    Err(ReadStop::TotalTimeout) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TotalTimeout,
                        });
                    }
                    Err(_) => {
                        let _ = io.send_bytes(ZHeader::with_pos(FrameType::Znak, 0).encode_hex());
                    }
                }
            }
            FrameType::Zfile => {
                let payload = match io.read_subpacket(use_crc32, io.config.header_timeout) {
                    Ok((payload, _end)) => payload,
                    Err(ReadStop::Cancelled | ReadStop::RemoteAbort) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                    }
                    Err(ReadStop::TotalTimeout) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TotalTimeout,
                        });
                    }
                    Err(ReadStop::Disconnected) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::Disconnected,
                        });
                    }
                    Err(_) => {
                        retries += 1;
                        if retries > io.config.max_retries {
                            if let Some(part) = current.take() {
                                part.cleanup();
                            }
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TooManyRetries,
                            });
                        }
                        let _ = io.send_bytes(ZHeader::with_pos(FrameType::Znak, 0).encode_hex());
                        continue;
                    }
                };
                retries = 0;
                if let Some(old) = current.take() {
                    old.cleanup();
                }
                let info = parse_zfile_info(&payload);
                let safe_name = super::sanitize::safe_filename(&info.name);
                // ZMODEM 协议位置字段只有 32 位，>= 4 GiB 的文件开头直接拒绝。
                if let Some(size) = info.size {
                    if size > MAX_PROTOCOL_FILE_SIZE {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::FileTooLarge {
                                name: safe_name,
                                size,
                            },
                        });
                    }
                    // 有声明大小时先检查保存目录剩余磁盘空间；查不到就跳过检查、不报错。
                    if let Some(available) = available_disk_space(&dir) {
                        if available < size {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::InsufficientDiskSpace {
                                    name: safe_name,
                                    required: size,
                                    available,
                                },
                            });
                        }
                    }
                }
                if let Some(rem) = info.files_remaining {
                    total_files_hint = total_files_hint.max(files_done + rem);
                } else {
                    total_files_hint = total_files_hint.max(files_done + 1);
                }
                match create_part_file(&dir, &info.name) {
                    Ok((name, part_path, file)) => {
                        let total_bytes = info.size.unwrap_or(0);
                        current = Some(OpenPart {
                            file,
                            part_path,
                            name: name.clone(),
                            expected_size: info.size,
                            pos: 0,
                            started_at: Instant::now(),
                        });
                        io.emit_progress(
                            ZmodemProgress {
                                direction,
                                file_name: name,
                                file_index: files_done + 1,
                                total_files: total_files_hint,
                                transferred: 0,
                                total_bytes,
                                speed_bps: 0,
                            },
                            true,
                        );
                        let zrpos = ZHeader::with_pos(FrameType::Zrpos, 0).encode_hex();
                        if !io.send_bytes(zrpos) {
                            if let Some(part) = current.take() {
                                part.cleanup();
                            }
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::WriteFailed,
                            });
                        }
                    }
                    Err(err) => {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: err,
                        });
                    }
                }
            }
            FrameType::Zdata => {
                let offset = u64::from(hdr.pos());
                let Some(part) = current.as_mut() else {
                    retries += 1;
                    if retries > io.config.max_retries {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TooManyRetries,
                        });
                    }
                    let _ = io.send_bytes(ZHeader::with_pos(FrameType::Zskip, 0).encode_hex());
                    continue;
                };
                if offset != part.pos {
                    retries += 1;
                    if retries > io.config.max_retries {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TooManyRetries,
                        });
                    }
                    let zrpos = ZHeader::with_pos(FrameType::Zrpos, part.pos as u32).encode_hex();
                    let _ = io.send_bytes(zrpos);
                    continue;
                }
                let mut stream_err: Option<(ZmodemOutcome, bool)> = None;
                let mut need_zrpos = false;
                loop {
                    match io.read_subpacket(use_crc32, io.config.header_timeout) {
                        Ok((data, end)) => {
                            retries = 0;
                            let next_pos = part.pos.checked_add(data.len() as u64);
                            if let Some(declared) = part.expected_size {
                                if next_pos.is_none_or(|p| p > declared) {
                                    stream_err = Some((
                                        ZmodemOutcome::Failed {
                                            direction,
                                            error: ZmodemError::ExceededDeclaredSize {
                                                name: part.name.clone(),
                                                declared,
                                            },
                                        },
                                        true,
                                    ));
                                    break;
                                }
                            } else if next_pos.is_none_or(|p| p > io.config.unknown_size_limit) {
                                stream_err = Some((
                                    ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::ExceededUnknownSizeLimit {
                                            name: part.name.clone(),
                                            limit: io.config.unknown_size_limit,
                                        },
                                    },
                                    true,
                                ));
                                break;
                            }
                            if let Err(err) = part.file.write_all(&data) {
                                stream_err = Some((
                                    ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::LocalWriteFailed {
                                            name: part.name.clone(),
                                            detail: err.to_string(),
                                        },
                                    },
                                    true,
                                ));
                                break;
                            }
                            part.pos = part.pos.saturating_add(data.len() as u64);
                            let elapsed = part.started_at.elapsed().as_secs_f64().max(0.001);
                            let speed_bps = (part.pos as f64 / elapsed) as u64;
                            let progress = ZmodemProgress {
                                direction,
                                file_name: part.name.clone(),
                                file_index: files_done + 1,
                                total_files: total_files_hint,
                                transferred: part.pos,
                                total_bytes: part.expected_size.unwrap_or(part.pos),
                                speed_bps,
                            };
                            io.emit_progress(progress, false);
                            if end.expects_ack()
                                && !io.send_bytes(
                                    ZHeader::with_pos(FrameType::Zack, part.pos as u32)
                                        .encode_hex(),
                                )
                            {
                                stream_err = Some((
                                    ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::WriteFailed,
                                    },
                                    false,
                                ));
                                break;
                            }
                            if !end.frame_continues() {
                                break;
                            }
                        }
                        Err(ReadStop::Cancelled) => {
                            stream_err = Some((ZmodemOutcome::Cancelled { direction }, true));
                            break;
                        }
                        Err(ReadStop::RemoteAbort) => {
                            stream_err = Some((ZmodemOutcome::Cancelled { direction }, false));
                            break;
                        }
                        Err(ReadStop::TotalTimeout) => {
                            stream_err = Some((
                                ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::TotalTimeout,
                                },
                                true,
                            ));
                            break;
                        }
                        Err(ReadStop::BadCrc | ReadStop::Timeout) => {
                            retries += 1;
                            if retries > io.config.max_retries {
                                stream_err = Some((
                                    ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::TooManyRetries,
                                    },
                                    true,
                                ));
                            } else {
                                need_zrpos = true;
                            }
                            break;
                        }
                        Err(ReadStop::Disconnected) => {
                            stream_err = Some((
                                ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::Disconnected,
                                },
                                false,
                            ));
                            break;
                        }
                    }
                }
                if let Some((outcome, should_abort)) = stream_err {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    if should_abort {
                        io.send_abort();
                    }
                    return io.finish_with_leftover(outcome);
                }
                if need_zrpos {
                    if let Some(part) = current.as_ref() {
                        let _ = io.send_bytes(
                            ZHeader::with_pos(FrameType::Zrpos, part.pos as u32).encode_hex(),
                        );
                    }
                }
            }
            FrameType::Zeof => {
                let eof_pos = u64::from(hdr.pos());
                if let Some(part) = current.take() {
                    if eof_pos != part.pos {
                        retries += 1;
                        if retries > io.config.max_retries {
                            part.cleanup();
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TooManyRetries,
                            });
                        }
                        let zrpos = ZHeader::with_pos(FrameType::Zrpos, part.pos as u32);
                        current = Some(part);
                        let _ = io.send_bytes(zrpos.encode_hex());
                        continue;
                    }
                    if let Some(expected) = part.expected_size {
                        if part.pos != expected {
                            let name = part.name.clone();
                            let actual = part.pos;
                            part.cleanup();
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::SizeMismatch {
                                    name,
                                    expected,
                                    actual,
                                },
                            });
                        }
                    }
                    let transferred = part.pos;
                    let safe_name = part.name.clone();
                    let part_path = part.part_path.clone();
                    let speed_bps = (transferred as f64
                        / part.started_at.elapsed().as_secs_f64().max(0.001))
                        as u64;
                    if let Err(err) = part.file.sync_all() {
                        drop(part.file);
                        let _ = std::fs::remove_file(&part_path);
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::LocalWriteFailed {
                                name: safe_name,
                                detail: err.to_string(),
                            },
                        });
                    }
                    drop(part.file);
                    let final_path = match finalize_no_overwrite(&dir, &safe_name, &part_path) {
                        Ok(path) => path,
                        Err(err) => {
                            let _ = std::fs::remove_file(&part_path);
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::FinalizeFailed {
                                    name: safe_name,
                                    detail: err.to_string(),
                                },
                            });
                        }
                    };
                    let final_name = final_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&safe_name)
                        .to_owned();
                    files_done += 1;
                    total_transferred_all = total_transferred_all.saturating_add(transferred);
                    io.emit_progress(
                        ZmodemProgress {
                            direction,
                            file_name: final_name,
                            file_index: files_done,
                            total_files: total_files_hint.max(files_done),
                            transferred,
                            total_bytes: transferred,
                            speed_bps,
                        },
                        true,
                    );
                }
                retries = 0;
                if !io.send_bytes(zrinit.encode_hex()) {
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::WriteFailed,
                    });
                }
            }
            FrameType::Zfin => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                let _ = io.send_bytes(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
                // 等待对端发来的 "OO"，消费掉以免印在终端上。
                let deadline = Instant::now() + OVER_AND_OUT_WAIT;
                loop {
                    io.drain_nonblocking();
                    if io.reader.try_consume_over_and_out() {
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait = (deadline - now).min(Duration::from_millis(40));
                    if let Ok(chunk) = io.rx_rx.recv_timeout(wait) {
                        io.reader.push(&chunk);
                    } else {
                        break;
                    }
                }
                return io.finish_with_leftover(ZmodemOutcome::Succeeded {
                    direction,
                    files: files_done,
                    bytes: total_transferred_all,
                });
            }
            FrameType::Zcan | FrameType::Zabort => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            FrameType::Zferr => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::RemoteFileError,
                });
            }
            _ => {
                retries += 1;
                if retries > io.config.max_retries {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TooManyRetries,
                    });
                }
            }
        }
    }
}

fn run_sender(
    mut io: WorkerIo,
    files: Vec<PathBuf>,
    remote_header: ZHeader,
    buffered_rx: Vec<u8>,
) -> WorkerDone {
    io.reader.push(&buffered_rx);
    let direction = ZmodemDirection::Send;

    let mut zrinit = remote_header;
    let total_files = files.len();

    // 预统计总字节数（用于 ZFILE 的 bytes_remaining 字段），同时提前拦截 >= 4 GiB 的文件。
    let mut file_sizes = Vec::with_capacity(files.len());
    let mut total_bytes_remaining = 0u64;
    for path in &files {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len > MAX_PROTOCOL_FILE_SIZE {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned();
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::FileTooLarge {
                    name: file_name,
                    size: len,
                },
            });
        }
        file_sizes.push(len);
        total_bytes_remaining = total_bytes_remaining.saturating_add(len);
    }

    let mut files_sent = 0usize;
    let mut total_bytes_sent = 0u64;

    for (idx, path) in files.iter().enumerate() {
        if io.is_cancelled() {
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
        }
        if io.remaining_total().is_none() {
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::TotalTimeout,
            });
        }

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(err) => {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::LocalReadFailed {
                        name: file_name,
                        detail: err.to_string(),
                    },
                });
            }
        };
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(err) => {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::LocalReadFailed {
                        name: file_name,
                        detail: err.to_string(),
                    },
                });
            }
        };
        let file_size = meta.len();
        if file_size > MAX_PROTOCOL_FILE_SIZE {
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::FileTooLarge {
                    name: file_name,
                    size: file_size,
                },
            });
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let use_crc32 = (zrinit.zrinit_flags() & CANFC32) != 0;
        let can_fdx = (zrinit.zrinit_flags() & CANFDX) != 0;
        let esc_ctl = io.config.esc_ctl || (zrinit.zrinit_flags() & ESCCTL) != 0;
        let remote_buf = usize::from(zrinit.zrinit_bufsize());

        let zfile_hdr = ZHeader::new(FrameType::Zfile, [0, 0, 0, 0]);
        let zfile_sub = format_zfile_info(
            &file_name,
            file_size,
            mtime,
            total_files - idx,
            total_bytes_remaining,
        );
        let zfile_sub_pkt = encode_subpacket(&zfile_sub, SubpacketEnd::Zcrcw, use_crc32, esc_ctl);
        let mut zfile_packet = encode_header(&zfile_hdr, use_crc32, esc_ctl);
        zfile_packet.extend_from_slice(&zfile_sub_pkt);
        if !io.send_bytes(zfile_packet) {
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::WriteFailed,
            });
        }
        let mut zfile_sent_at = Instant::now();

        // 等远端 ZRPOS / ZSKIP / ZCRC。
        let mut offset = 0u64;
        let mut skip_file = false;
        let mut retries = 0usize;
        loop {
            match io.read_header(io.config.header_timeout) {
                Ok((_, hdr)) => match hdr.kind {
                    FrameType::Zrpos => {
                        offset = u64::from(hdr.pos());
                        break;
                    }
                    FrameType::Zskip => {
                        skip_file = true;
                        break;
                    }
                    FrameType::Zcrc => {
                        retries += 1;
                        if retries > io.config.max_retries {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TooManyRetries,
                            });
                        }
                        let crc_val = compute_file_crc32(&mut file, u64::from(hdr.pos()));
                        let zcrc = ZHeader::with_pos(FrameType::Zcrc, crc_val);
                        let pkt = encode_header(&zcrc, use_crc32, esc_ctl);
                        if !io.send_bytes(pkt) {
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::WriteFailed,
                            });
                        }
                    }
                    FrameType::Zrinit => {
                        zrinit = hdr;
                        retries += 1;
                        if retries > io.config.max_retries {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::ProtocolRejected,
                            });
                        }
                        // 等 ZFILE 回复期间，刚排在管道里的旧 ZRINIT 不能立刻当成拒绝并重发 ZFILE；
                        // 只有超过宽限时间再收到 ZRINIT 才重发 ZFILE。
                        if zfile_sent_at.elapsed() >= STALE_ZRINIT_GRACE {
                            let sub_pkt = encode_subpacket(
                                &zfile_sub,
                                SubpacketEnd::Zcrcw,
                                use_crc32,
                                esc_ctl,
                            );
                            let mut resend = encode_header(&zfile_hdr, use_crc32, esc_ctl);
                            resend.extend_from_slice(&sub_pkt);
                            if !io.send_bytes(resend) {
                                return io.finish_with_leftover(ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::WriteFailed,
                                });
                            }
                            zfile_sent_at = Instant::now();
                        }
                    }
                    FrameType::Znak => {
                        retries += 1;
                        if retries > io.config.max_retries {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::ProtocolRejected,
                            });
                        }
                        let sub_pkt =
                            encode_subpacket(&zfile_sub, SubpacketEnd::Zcrcw, use_crc32, esc_ctl);
                        let mut resend = encode_header(&zfile_hdr, use_crc32, esc_ctl);
                        resend.extend_from_slice(&sub_pkt);
                        if !io.send_bytes(resend) {
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::WriteFailed,
                            });
                        }
                        zfile_sent_at = Instant::now();
                    }
                    FrameType::Zcan | FrameType::Zabort => {
                        return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                    }
                    FrameType::Zferr => {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::RemoteFileError,
                        });
                    }
                    _ => {
                        retries += 1;
                        if retries > io.config.max_retries {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TooManyRetries,
                            });
                        }
                    }
                },
                Err(ReadStop::Cancelled) => {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                }
                Err(ReadStop::RemoteAbort) => {
                    return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                }
                Err(ReadStop::TotalTimeout) => {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TotalTimeout,
                    });
                }
                Err(ReadStop::BadCrc | ReadStop::Timeout) => {
                    retries += 1;
                    if retries > io.config.max_retries {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TooManyRetries,
                        });
                    }
                    let sub_pkt =
                        encode_subpacket(&zfile_sub, SubpacketEnd::Zcrcw, use_crc32, esc_ctl);
                    let mut resend = encode_header(&zfile_hdr, use_crc32, esc_ctl);
                    resend.extend_from_slice(&sub_pkt);
                    if !io.send_bytes(resend) {
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::WriteFailed,
                        });
                    }
                    zfile_sent_at = Instant::now();
                }
                Err(ReadStop::Disconnected) => {
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::Disconnected,
                    });
                }
            }
        }

        total_bytes_remaining = total_bytes_remaining.saturating_sub(file_sizes[idx]);
        if skip_file {
            continue;
        }

        let chunk_cap = if remote_buf > 0 {
            remote_buf.min(CHUNK_SIZE_DEFAULT)
        } else if can_fdx {
            CHUNK_SIZE_STREAM
        } else {
            CHUNK_SIZE_DEFAULT
        };
        let mut buf = vec![0u8; chunk_cap];
        let started_at = Instant::now();

        io.emit_progress(
            ZmodemProgress {
                direction,
                file_name: file_name.clone(),
                file_index: idx + 1,
                total_files,
                transferred: offset,
                total_bytes: file_size,
                speed_bps: 0,
            },
            true,
        );

        let mut file_done = false;
        let mut send_retries = 0usize;
        while !file_done {
            if io.is_cancelled() {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            if io.remaining_total().is_none() {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::TotalTimeout,
                });
            }

            if let Err(err) = file.seek(SeekFrom::Start(offset)) {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::LocalReadFailed {
                        name: file_name,
                        detail: err.to_string(),
                    },
                });
            }

            // 发 ZDATA(offset) 帧头。
            if !io.send_bytes(encode_header(
                &ZHeader::with_pos(FrameType::Zdata, offset as u32),
                use_crc32,
                esc_ctl,
            )) {
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::WriteFailed,
                });
            }

            let mut window_sent = 0usize;
            let mut sent_any_subpacket = false;
            loop {
                if io.is_cancelled() {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                }
                if io.remaining_total().is_none() {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TotalTimeout,
                    });
                }

                // 非阻塞检查远端有没有发 ZRPOS 重传请求或 ZCAN 中止。
                io.drain_nonblocking();
                match io.reader.try_read_header() {
                    ReadHeaderOutcome::Abort => {
                        return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                    }
                    ReadHeaderOutcome::Header(_, hdr) => match hdr.kind {
                        FrameType::Zrpos => {
                            offset = u64::from(hdr.pos());
                            send_retries += 1;
                            if send_retries > io.config.max_retries {
                                io.send_abort();
                                return io.finish_with_leftover(ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::TooManyRetries,
                                });
                            }
                            break;
                        }
                        FrameType::Zskip => {
                            file_done = true;
                            break;
                        }
                        FrameType::Zcan | FrameType::Zabort => {
                            let outcome = ZmodemOutcome::Cancelled { direction };
                            return io.finish_with_leftover(outcome);
                        }
                        _ => {}
                    },
                    _ => {}
                }

                let read_n = match file.read(&mut buf) {
                    Ok(n) => n,
                    Err(err) => {
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::LocalReadFailed {
                                name: file_name,
                                detail: err.to_string(),
                            },
                        });
                    }
                };
                if read_n == 0 {
                    // 0 字节文件（或断点已在文件末尾）：先发一个空的 ZCRCE 子包结束 ZDATA 帧，
                    // 否则 lrzsz rz 会把后面的 ZEOF 当成子包正文并一直重发 ZRPOS(0)。
                    if !sent_any_subpacket {
                        let empty_end =
                            encode_subpacket(&[], SubpacketEnd::Zcrce, use_crc32, esc_ctl);
                        if !io.send_bytes(empty_end) {
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::WriteFailed,
                            });
                        }
                    }
                    // 文件已经发完，发 ZEOF。
                    let zeof = ZHeader::with_pos(FrameType::Zeof, offset as u32);
                    let pkt = encode_header(&zeof, use_crc32, esc_ctl);
                    if !io.send_bytes(pkt) {
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::WriteFailed,
                        });
                    }
                    // 等远端 ZRINIT（或 ZRPOS 重传 / ZSKIP）。
                    match wait_after_eof(&mut io) {
                        EofReply::NextFile(next_init) => {
                            zrinit = next_init;
                            files_sent += 1;
                            total_bytes_sent = total_bytes_sent.saturating_add(offset);
                            file_done = true;
                            break;
                        }
                        EofReply::Skip => {
                            file_done = true;
                            break;
                        }
                        EofReply::Seek(new_pos) => {
                            offset = new_pos;
                            send_retries += 1;
                            if send_retries > io.config.max_retries {
                                io.send_abort();
                                return io.finish_with_leftover(ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::TooManyRetries,
                                });
                            }
                            break;
                        }
                        EofReply::Stop(outcome) => {
                            let cancelled = matches!(outcome, ZmodemOutcome::Cancelled { .. });
                            if cancelled && io.is_cancelled() {
                                io.send_abort();
                            }
                            return io.finish_with_leftover(outcome);
                        }
                    }
                }

                offset = offset.saturating_add(read_n as u64);
                window_sent = window_sent.saturating_add(read_n);
                sent_any_subpacket = true;
                let at_eof = offset >= file_size;
                let window_full = remote_buf > 0 && window_sent >= remote_buf;
                let end = if at_eof {
                    SubpacketEnd::Zcrce
                } else if window_full {
                    SubpacketEnd::Zcrcw
                } else {
                    SubpacketEnd::Zcrcg
                };

                let pkt = encode_subpacket(&buf[..read_n], end, use_crc32, esc_ctl);
                if !io.send_bytes(pkt) {
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::WriteFailed,
                    });
                }

                let speed_bps =
                    (offset as f64 / started_at.elapsed().as_secs_f64().max(0.001)) as u64;
                io.emit_progress(
                    ZmodemProgress {
                        direction,
                        file_name: file_name.clone(),
                        file_index: idx + 1,
                        total_files,
                        transferred: offset,
                        total_bytes: file_size,
                        speed_bps,
                    },
                    at_eof,
                );

                if window_full {
                    window_sent = 0;
                    // 受限窗口：等 ZACK 或 ZRPOS。
                    match io.read_header(io.config.header_timeout) {
                        Ok((_, hdr)) => match hdr.kind {
                            FrameType::Zack => break, // 下一轮重发 ZDATA(offset)
                            FrameType::Zrpos => {
                                offset = u64::from(hdr.pos());
                                send_retries += 1;
                                if send_retries > io.config.max_retries {
                                    io.send_abort();
                                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::TooManyRetries,
                                    });
                                }
                                break;
                            }
                            FrameType::Zcan | FrameType::Zabort => {
                                let outcome = ZmodemOutcome::Cancelled { direction };
                                return io.finish_with_leftover(outcome);
                            }
                            _ => {
                                send_retries += 1;
                                if send_retries > io.config.max_retries {
                                    io.send_abort();
                                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                                        direction,
                                        error: ZmodemError::TooManyRetries,
                                    });
                                }
                            }
                        },
                        Err(ReadStop::Cancelled) => {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                        }
                        Err(ReadStop::RemoteAbort) => {
                            return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                        }
                        Err(ReadStop::TotalTimeout) => {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TotalTimeout,
                            });
                        }
                        Err(_) => {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::TooManyRetries,
                            });
                        }
                    }
                }
            }
        }
    }

    // 全部文件发完：ZFIN -> 等 ZFIN -> 发 "OO"。
    if !io.send_bytes(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex()) {
        return io.finish_with_leftover(ZmodemOutcome::Failed {
            direction,
            error: ZmodemError::WriteFailed,
        });
    }
    let deadline = Instant::now() + io.config.header_timeout;
    let mut zfin_retries = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match io.read_header(remaining) {
            Ok((_, hdr)) if hdr.kind == FrameType::Zfin => {
                let _ = io.send_bytes(b"OO".to_vec());
                break;
            }
            Ok((_, hdr)) if matches!(hdr.kind, FrameType::Zcan | FrameType::Zabort) => {
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            Ok(_) => {
                zfin_retries += 1;
                if zfin_retries > io.config.max_retries {
                    break;
                }
            }
            Err(ReadStop::Cancelled) => {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            Err(ReadStop::RemoteAbort) => {
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            Err(_) => break,
        }
    }

    io.finish_with_leftover(ZmodemOutcome::Succeeded {
        direction,
        files: files_sent,
        bytes: total_bytes_sent,
    })
}

enum EofReply {
    NextFile(ZHeader),
    Skip,
    Seek(u64),
    Stop(ZmodemOutcome),
}

fn wait_after_eof(io: &mut WorkerIo) -> EofReply {
    let direction = ZmodemDirection::Send;
    let mut retries = 0usize;
    loop {
        match io.read_header(io.config.header_timeout) {
            Ok((_, hdr)) => match hdr.kind {
                FrameType::Zrinit => return EofReply::NextFile(hdr),
                FrameType::Zskip => return EofReply::Skip,
                FrameType::Zrpos => return EofReply::Seek(u64::from(hdr.pos())),
                FrameType::Zcan | FrameType::Zabort => {
                    return EofReply::Stop(ZmodemOutcome::Cancelled { direction });
                }
                FrameType::Zferr => {
                    return EofReply::Stop(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::RemoteFileError,
                    });
                }
                _ => {
                    retries += 1;
                    if retries > io.config.max_retries {
                        return EofReply::Stop(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::TooManyRetries,
                        });
                    }
                }
            },
            Err(ReadStop::Cancelled | ReadStop::RemoteAbort) => {
                return EofReply::Stop(ZmodemOutcome::Cancelled { direction });
            }
            Err(ReadStop::TotalTimeout) => {
                return EofReply::Stop(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::TotalTimeout,
                });
            }
            Err(ReadStop::BadCrc | ReadStop::Timeout) => {
                retries += 1;
                if retries > io.config.max_retries {
                    return EofReply::Stop(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::TooManyRetries,
                    });
                }
            }
            Err(ReadStop::Disconnected) => {
                return EofReply::Stop(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::Disconnected,
                });
            }
        }
    }
}

fn encode_header(hdr: &ZHeader, use_crc32: bool, esc_ctl: bool) -> Vec<u8> {
    if use_crc32 {
        hdr.encode_bin32(esc_ctl)
    } else {
        hdr.encode_bin(esc_ctl)
    }
}

fn compute_file_crc32(file: &mut File, len: u64) -> u32 {
    if file.seek(SeekFrom::Start(0)).is_err() {
        return 0;
    }
    let mut crc = 0xFFFF_FFFFu32;
    let mut remaining = len;
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                crc = super::crc::crc32_update(crc, &buf[..n]);
                remaining -= n as u64;
            }
        }
    }
    !crc
}

fn contains_five_cans(bytes: &[u8]) -> bool {
    let mut run = 0usize;
    for &b in bytes {
        if b == super::frame::ZDLE {
            run += 1;
            if run >= 5 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在进程内把两端的 `ZmodemBridge`（接收端 <-> 发送端）直连对传，验证完整的文件收发、CRC、重名避让与剩余字节归还。
    #[tokio::test]
    async fn full_duplex_bridge_roundtrip_transfers_multiple_files_and_returns_leftover() {
        let src_dir = tempfile::tempdir().expect("src");
        let dst_dir = tempfile::tempdir().expect("dst");
        let file_a = src_dir.path().join("hello.txt");
        let file_b = src_dir.path().join("binary.bin");
        let payload_a = b"Hello ZeeTerm ZMODEM!\r\nLine 2\n".repeat(200);
        let payload_b: Vec<u8> = (0..32_768).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        std::fs::write(&file_a, &payload_a).expect("write a");
        std::fs::write(&file_b, &payload_b).expect("write b");
        // 在目标目录预置同名文件，验证自动重命名不覆盖。
        std::fs::write(dst_dir.path().join("hello.txt"), b"existing").expect("seed existing");

        let (a_to_b_tx, mut a_to_b_rx) = tokio_mpsc::channel::<Vec<u8>>(64);
        let (b_to_a_tx, mut b_to_a_rx) = tokio_mpsc::channel::<Vec<u8>>(64);
        let (a_ev_tx, mut a_ev_rx) = tokio_mpsc::unbounded_channel();
        let (b_ev_tx, mut b_ev_rx) = tokio_mpsc::unbounded_channel();

        let mut receiver_bridge = ZmodemBridge::new(ZmodemConfig::default(), a_to_b_tx, a_ev_tx);
        let mut sender_bridge = ZmodemBridge::new(ZmodemConfig::default(), b_to_a_tx, b_ev_tx);

        // 远端（sender）发出 ZRQINIT，接收端检测到 Offer(Receive)。
        let zrqinit = ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex();
        let FeedAction::Pass { bytes, offer } = receiver_bridge.feed_rx(zrqinit) else {
            panic!("should trigger receive offer");
        };
        assert!(bytes.is_empty());
        assert_eq!(offer, Some(ZmodemDirection::Receive));

        let recv_cmd = ZmodemCommand::AcceptReceive(dst_dir.path().to_path_buf());
        let mut recv_done = receiver_bridge
            .handle_command(recv_cmd)
            .expect("receiver worker");

        // 接收端会立刻发出 ZRINIT，用它触发发送端 Offer(Send)。
        let zrinit_wire = a_to_b_rx.recv().await.expect("zrinit");
        let FeedAction::Pass { offer, .. } = sender_bridge.feed_rx(zrinit_wire) else {
            panic!("should trigger send offer");
        };
        assert_eq!(offer, Some(ZmodemDirection::Send));
        let send_cmd = ZmodemCommand::AcceptSend(vec![file_a, file_b]);
        let mut send_done = sender_bridge
            .handle_command(send_cmd)
            .expect("sender worker");

        let mut recv_result = None;
        let mut send_result = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while recv_result.is_none() || send_result.is_none() {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => panic!("transfer timed out"),
                Some(bytes) = a_to_b_rx.recv() => {
                    sender_bridge.feed_rx(bytes);
                }
                Some(bytes) = b_to_a_rx.recv() => {
                    if bytes == b"OO" {
                        // 模拟发送端（远端 sz）发出 "OO" 后紧接着在同一包/下一刻打出的 shell 提示符。
                        let mut combined = bytes;
                        combined.extend_from_slice(b"user@host:~$ ");
                        receiver_bridge.feed_rx(combined);
                    } else {
                        receiver_bridge.feed_rx(bytes);
                    }
                }
                Ok(done) = &mut send_done, if send_result.is_none() => {
                    let leftover = sender_bridge.finish_worker(done);
                    assert!(leftover.is_empty());
                    send_result = Some(());
                }
                Ok(done) = &mut recv_done, if recv_result.is_none() => {
                    let leftover = receiver_bridge.finish_worker(done);
                    assert_eq!(leftover, b"user@host:~$ ");
                    recv_result = Some(());
                }
            }
        }

        // 确认事件序列里都带上了 Succeeded。
        let mut a_finished = None;
        while let Ok(ev) = a_ev_rx.try_recv() {
            if let ZmodemBridgeEvent::Finished(out) = ev {
                a_finished = Some(out);
            }
        }
        let total_bytes = (payload_a.len() + payload_b.len()) as u64;
        let expected_recv = Some(ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Receive,
            files: 2,
            bytes: total_bytes,
        });
        assert_eq!(a_finished, expected_recv);

        let mut b_finished = None;
        while let Ok(ev) = b_ev_rx.try_recv() {
            if let ZmodemBridgeEvent::Finished(out) = ev {
                b_finished = Some(out);
            }
        }
        let expected_send = Some(ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Send,
            files: 2,
            bytes: total_bytes,
        });
        assert_eq!(b_finished, expected_send);

        // 验证落盘内容与已有文件未被覆盖。
        let orig = std::fs::read(dst_dir.path().join("hello.txt")).expect("orig");
        assert_eq!(orig, b"existing");
        let recv_a = std::fs::read(dst_dir.path().join("hello (1).txt")).expect("recv a");
        assert_eq!(recv_a, payload_a);
        let recv_b = std::fs::read(dst_dir.path().join("binary.bin")).expect("recv b");
        assert_eq!(recv_b, payload_b);
    }

    #[tokio::test]
    async fn cancelling_while_waiting_sends_can_abort_and_returns_idle() {
        let (out_tx, mut out_rx) = tokio_mpsc::channel(8);
        let (ev_tx, mut ev_rx) = tokio_mpsc::unbounded_channel();
        let mut bridge = ZmodemBridge::new(ZmodemConfig::default(), out_tx, ev_tx);

        let zrinit = ZHeader::zrinit(CANFDX | CANFC32, 0).encode_hex();
        let _ = bridge.feed_rx(zrinit);
        assert!(bridge.is_active());

        bridge.cancel();
        assert!(!bridge.is_active());
        assert_eq!(out_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        let cancelled = ZmodemBridgeEvent::Finished(ZmodemOutcome::Cancelled {
            direction: ZmodemDirection::Send,
        });
        assert!(events.contains(&cancelled));
    }
}
