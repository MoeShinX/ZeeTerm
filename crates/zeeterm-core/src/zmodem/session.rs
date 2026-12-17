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
const SEND_POLL_WAIT: Duration = Duration::from_millis(20);
/// 收完 ZFIN 后等远端 sz 的 "OO"。收到就立即结束；按远距离链路的往返时间留足余量（350 毫秒在跨洋链路上实测不够）。
const OVER_AND_OUT_WAIT: Duration = Duration::from_secs(2);
const STALE_ZRINIT_GRACE: Duration = Duration::from_secs(2);
const DRAIN_BUF_CAP: usize = 256 * 1024;
const CHUNK_SIZE_STREAM: usize = 8192;
const CHUNK_SIZE_DEFAULT: usize = 4096;

/// 桥接层发给会话任务 / 界面的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZmodemBridgeEvent {
    /// 检测到远端发起邀请，请界面在窗格内显示确认卡片（不自动弹系统选择框）。
    Offer {
        direction: ZmodemDirection,
    },
    /// 邀请被忽略、超时或本会话禁用了 ZMODEM，请界面安静关闭提示卡片。
    OfferDismissed {
        direction: ZmodemDirection,
    },
    Progress(ZmodemProgress),
    Finished(ZmodemOutcome),
}

/// 界面通过后端发给 ZMODEM 桥的控制命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZmodemCommand {
    /// 用户点击卡片上的「选择目录… / 选择文件…」，开始接管远端输出等待选择结果。
    BeginPicker,
    AcceptReceive(PathBuf),
    AcceptSend(Vec<PathBuf>),
    /// 用户点击卡片上的「忽略」（不发 CAN，进入冷却期）。
    Dismiss,
    /// 用户点击「本会话忽略 ZMODEM」（后续不再检测，不发 CAN 若尚未接管）。
    DisableForSession,
    /// 取消当前等待选择或进行中的传输。
    Cancel,
}

/// `handle_command` 返回给会话循环的结果。
#[derive(Debug, Default)]
pub struct CommandAction {
    /// 若启动了传输工作线程，会话循环需监听并在结束后调用 [`ZmodemBridge::finish_worker`]。
    pub worker: Option<oneshot::Receiver<WorkerDone>>,
    /// 取消等待选文件期间需要归还给终端显示的已缓冲字节。
    pub pass_through: Vec<u8>,
}

/// `feed_rx` 返回给会话循环的动作。
#[derive(Debug, PartialEq, Eq)]
pub enum FeedAction {
    /// 未接管输出（空闲、冷却、禁用、或卡片等待用户点击中）：字节照常送进终端。
    Pass {
        bytes: Vec<u8>,
        offer: Option<ZmodemDirection>,
    },
    /// ZMODEM 已接管输出（打开选择框或传输中）：来向字节不进终端。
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
    /// 窗格内提示卡片展示中：不吞终端输出、不屏蔽键盘、60 秒后自动超时并进入冷却。
    Prompting {
        direction: ZmodemDirection,
        remote_header: ZHeader,
        started_at: Instant,
    },
    /// 用户已点击「选择…」，原生选择框打开中：接管并缓冲远端输出，取消或超时时归还缓冲并发 CAN。
    WaitingForPicker {
        direction: ZmodemDirection,
        remote_header: ZHeader,
        started_at: Instant,
        buffered_rx: Vec<u8>,
    },
    Transferring {
        cancel: Arc<AtomicBool>,
        rx_tx: mpsc::Sender<Vec<u8>>,
        /// 工作线程退出到 `finish_worker` 之间到达的字节（例如 `OO` 之后的提示符），绝不丢弃。
        post_worker_rx: Vec<u8>,
    },
}

/// 会话级 ZMODEM 控制器：由 SSH / Telnet / 串口会话循环持有。
pub struct ZmodemBridge {
    config: ZmodemConfig,
    detector: ZmodemDetector,
    state: State,
    cooldown_until: Option<Instant>,
    disabled_for_session: bool,
    out_tx: tokio_mpsc::Sender<Vec<u8>>,
    abort_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
    events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
}

impl ZmodemBridge {
    pub fn new(
        config: ZmodemConfig,
        out_tx: tokio_mpsc::Sender<Vec<u8>>,
        abort_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
        events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
    ) -> Self {
        Self {
            config,
            detector: ZmodemDetector::new(),
            state: State::Idle,
            cooldown_until: None,
            disabled_for_session: false,
            out_tx,
            abort_tx,
            events_tx,
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    pub fn is_capturing(&self) -> bool {
        matches!(
            self.state,
            State::WaitingForPicker { .. } | State::Transferring { .. }
        )
    }

    pub fn needs_timeout_tick(&self) -> bool {
        matches!(
            self.state,
            State::Prompting { .. } | State::WaitingForPicker { .. }
        )
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled_for_session
    }

    /// 供 AI 终端接管会话前调用：如果正挂着未确认的提示卡片，安静关闭（不发 CAN）并重置检测器。
    pub fn dismiss_prompt_for_ai(&mut self) {
        self.detector.reset();
        if let State::Prompting { direction, .. } = &self.state {
            let dir = *direction;
            self.state = State::Idle;
            let _ = self
                .events_tx
                .send(ZmodemBridgeEvent::OfferDismissed { direction: dir });
        }
    }

    /// 周期性检查等待超时（卡片等待 / 打开选择框等待）。
    /// 返回需要归还给终端显示的已缓冲字节（若有）。
    pub fn check_timeout(&mut self) -> Vec<u8> {
        let now = Instant::now();
        match &self.state {
            State::Prompting { started_at, .. }
                if now.duration_since(*started_at) >= self.config.wait_timeout =>
            {
                let State::Prompting { direction, .. } =
                    std::mem::replace(&mut self.state, State::Idle)
                else {
                    return Vec::new();
                };
                self.detector.reset();
                self.enter_cooldown(now);
                let _ = self
                    .events_tx
                    .send(ZmodemBridgeEvent::OfferDismissed { direction });
                Vec::new()
            }
            State::WaitingForPicker { started_at, .. }
                if now.duration_since(*started_at) >= self.config.wait_timeout =>
            {
                let State::WaitingForPicker {
                    direction,
                    buffered_rx,
                    ..
                } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return Vec::new();
                };
                self.detector.reset();
                self.enter_cooldown(now);
                let _ = self.abort_tx.send(CAN_ABORT.to_vec());
                let _ =
                    self.events_tx
                        .send(ZmodemBridgeEvent::Finished(ZmodemOutcome::Cancelled {
                            direction,
                        }));
                buffered_rx
            }
            _ => Vec::new(),
        }
    }

    fn enter_cooldown(&mut self, now: Instant) {
        if !self.config.cooldown.is_zero() {
            self.cooldown_until = Some(now + self.config.cooldown);
        }
    }

    fn in_cooldown(&mut self, now: Instant) -> bool {
        match self.cooldown_until {
            Some(until) if now < until => true,
            Some(_) => {
                self.cooldown_until = None;
                false
            }
            None => false,
        }
    }

    /// 处理刚从远端收到的原始字节。
    pub fn feed_rx(&mut self, bytes: Vec<u8>) -> FeedAction {
        let mut flushed = self.check_timeout();
        if bytes.is_empty() {
            if !flushed.is_empty() {
                return FeedAction::Pass {
                    bytes: flushed,
                    offer: None,
                };
            }
            return if self.is_capturing() {
                FeedAction::Consumed
            } else {
                FeedAction::Pass { bytes, offer: None }
            };
        }

        let now = Instant::now();
        if matches!(self.state, State::Idle) && (self.disabled_for_session || self.in_cooldown(now))
        {
            // 本会话禁用或冷却期内：不检测、不吞字节，原样显示在终端里。
            return FeedAction::Pass {
                bytes: prepend_bytes(flushed, bytes),
                offer: None,
            };
        }

        match &mut self.state {
            State::Idle => match self.detector.feed(bytes) {
                DetectOutcome::Pass(pass) => FeedAction::Pass {
                    bytes: prepend_bytes(flushed, pass),
                    offer: None,
                },
                DetectOutcome::Triggered {
                    mut pass_through,
                    direction,
                    header,
                    trailing,
                    ..
                } => {
                    // 提示卡片显示期间不吞终端输出：触发头之后紧跟的字节也一并放行给终端。
                    pass_through.extend_from_slice(&trailing);
                    self.state = State::Prompting {
                        direction,
                        remote_header: header,
                        started_at: now,
                    };
                    let _ = self.events_tx.send(ZmodemBridgeEvent::Offer { direction });
                    FeedAction::Pass {
                        bytes: prepend_bytes(flushed, pass_through),
                        offer: Some(direction),
                    }
                }
            },
            State::Prompting { .. } => {
                // 卡片显示期间（用户还没点「选择…」）照常把终端输出显示出来，绝不吞字。
                FeedAction::Pass {
                    bytes: prepend_bytes(flushed, bytes),
                    offer: None,
                }
            }
            State::WaitingForPicker {
                direction,
                buffered_rx,
                ..
            } => {
                // 等待系统选择框期间，如果远端发了连续 5 个 CAN，提前结束等待并归还之前缓冲的输出。
                if contains_five_cans(&bytes) {
                    let dir = *direction;
                    let State::WaitingForPicker {
                        buffered_rx: returned,
                        ..
                    } = std::mem::replace(&mut self.state, State::Idle)
                    else {
                        return FeedAction::Consumed;
                    };
                    self.detector.reset();
                    self.enter_cooldown(now);
                    let ev =
                        ZmodemBridgeEvent::Finished(ZmodemOutcome::Cancelled { direction: dir });
                    let _ = self.events_tx.send(ev);
                    flushed.extend_from_slice(&returned);
                    return if flushed.is_empty() {
                        FeedAction::Consumed
                    } else {
                        FeedAction::Pass {
                            bytes: flushed,
                            offer: None,
                        }
                    };
                }
                if buffered_rx.len() + bytes.len() <= MAX_WAIT_BUFFER {
                    buffered_rx.extend_from_slice(&bytes);
                }
                FeedAction::Consumed
            }
            State::Transferring {
                rx_tx,
                post_worker_rx,
                ..
            } => {
                // 工作线程退出到 finish_worker 之间如果又有数据（如 OO 之后的 shell 提示符），
                // rx_tx.send 会返回 Err(returned)，这里暂存起来等 finish_worker 一并归还终端。
                if let Err(mpsc::SendError(returned)) = rx_tx.send(bytes) {
                    post_worker_rx.extend_from_slice(&returned);
                }
                FeedAction::Consumed
            }
        }
    }

    /// 处理界面发来的 ZMODEM 控制命令。
    /// 先 `match &self.state` 核对状态和方向匹配后再迁移，绝不会因重复或过期命令破坏进行中的状态。
    pub fn handle_command(&mut self, cmd: ZmodemCommand) -> CommandAction {
        let mut pass_through = self.check_timeout();
        match cmd {
            ZmodemCommand::BeginPicker => {
                if !matches!(self.state, State::Prompting { .. }) {
                    return CommandAction {
                        worker: None,
                        pass_through,
                    };
                }
                let State::Prompting {
                    direction,
                    remote_header,
                    ..
                } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return CommandAction {
                        worker: None,
                        pass_through,
                    };
                };
                self.state = State::WaitingForPicker {
                    direction,
                    remote_header,
                    started_at: Instant::now(),
                    buffered_rx: Vec::new(),
                };
                CommandAction {
                    worker: None,
                    pass_through,
                }
            }
            ZmodemCommand::AcceptReceive(dir) => {
                let matches_receive = matches!(
                    &self.state,
                    State::Prompting {
                        direction: ZmodemDirection::Receive,
                        ..
                    } | State::WaitingForPicker {
                        direction: ZmodemDirection::Receive,
                        ..
                    }
                );
                if !matches_receive {
                    return CommandAction {
                        worker: None,
                        pass_through,
                    };
                }
                let buffered_rx = match std::mem::replace(&mut self.state, State::Idle) {
                    State::WaitingForPicker { buffered_rx, .. } => buffered_rx,
                    State::Prompting { .. } => Vec::new(),
                    other => {
                        self.state = other;
                        return CommandAction {
                            worker: None,
                            pass_through,
                        };
                    }
                };
                CommandAction {
                    worker: Some(self.spawn_worker(WorkerTask::Receive { dir, buffered_rx })),
                    pass_through,
                }
            }
            ZmodemCommand::AcceptSend(files) => {
                let matches_send = matches!(
                    &self.state,
                    State::Prompting {
                        direction: ZmodemDirection::Send,
                        ..
                    } | State::WaitingForPicker {
                        direction: ZmodemDirection::Send,
                        ..
                    }
                );
                if !matches_send {
                    return CommandAction {
                        worker: None,
                        pass_through,
                    };
                }
                let (remote_header, buffered_rx, was_capturing) =
                    match std::mem::replace(&mut self.state, State::Idle) {
                        State::WaitingForPicker {
                            remote_header,
                            buffered_rx,
                            ..
                        } => (remote_header, buffered_rx, true),
                        State::Prompting { remote_header, .. } => {
                            (remote_header, Vec::new(), false)
                        }
                        other => {
                            self.state = other;
                            return CommandAction {
                                worker: None,
                                pass_through,
                            };
                        }
                    };
                if files.is_empty() {
                    self.detector.reset();
                    self.enter_cooldown(Instant::now());
                    if was_capturing {
                        pass_through.extend_from_slice(&buffered_rx);
                        let _ = self.abort_tx.send(CAN_ABORT.to_vec());
                        let cancelled = ZmodemOutcome::Cancelled {
                            direction: ZmodemDirection::Send,
                        };
                        let _ = self.events_tx.send(ZmodemBridgeEvent::Finished(cancelled));
                    } else {
                        let _ = self.events_tx.send(ZmodemBridgeEvent::OfferDismissed {
                            direction: ZmodemDirection::Send,
                        });
                    }
                    return CommandAction {
                        worker: None,
                        pass_through,
                    };
                }
                CommandAction {
                    worker: Some(self.spawn_worker(WorkerTask::Send {
                        files,
                        remote_header,
                        buffered_rx,
                    })),
                    pass_through,
                }
            }
            ZmodemCommand::Dismiss => {
                if matches!(self.state, State::Prompting { .. }) {
                    let State::Prompting { direction, .. } =
                        std::mem::replace(&mut self.state, State::Idle)
                    else {
                        return CommandAction {
                            worker: None,
                            pass_through,
                        };
                    };
                    self.detector.reset();
                    self.enter_cooldown(Instant::now());
                    let _ = self
                        .events_tx
                        .send(ZmodemBridgeEvent::OfferDismissed { direction });
                }
                CommandAction {
                    worker: None,
                    pass_through,
                }
            }
            ZmodemCommand::DisableForSession => {
                self.disabled_for_session = true;
                self.detector.reset();
                match &self.state {
                    State::Idle => {}
                    State::Prompting { .. } => {
                        let State::Prompting { direction, .. } =
                            std::mem::replace(&mut self.state, State::Idle)
                        else {
                            return CommandAction {
                                worker: None,
                                pass_through,
                            };
                        };
                        let _ = self
                            .events_tx
                            .send(ZmodemBridgeEvent::OfferDismissed { direction });
                    }
                    State::WaitingForPicker { .. } | State::Transferring { .. } => {
                        let returned = self.cancel();
                        pass_through.extend_from_slice(&returned);
                    }
                }
                CommandAction {
                    worker: None,
                    pass_through,
                }
            }
            ZmodemCommand::Cancel => {
                let returned = self.cancel();
                pass_through.extend_from_slice(&returned);
                CommandAction {
                    worker: None,
                    pass_through,
                }
            }
        }
    }

    /// 取消当前等待或进行中的 ZMODEM 传输。
    ///
    /// - 提示卡片尚未点击「选择…」时取消：按忽略处理，**不发 CAN**，进入冷却期；
    /// - 打开选择框后取消：已接管输出，归还缓冲字节并发正规 `CAN_ABORT`，进入冷却期；
    /// - 传输进行中取消：置位取消标志，由工作线程发送 `CAN_ABORT` 并经 `finish_worker` 收尾。
    pub fn cancel(&mut self) -> Vec<u8> {
        let now = Instant::now();
        match &self.state {
            State::Idle => Vec::new(),
            State::Prompting { .. } => {
                let State::Prompting { direction, .. } =
                    std::mem::replace(&mut self.state, State::Idle)
                else {
                    return Vec::new();
                };
                self.detector.reset();
                self.enter_cooldown(now);
                let _ = self
                    .events_tx
                    .send(ZmodemBridgeEvent::OfferDismissed { direction });
                Vec::new()
            }
            State::WaitingForPicker { .. } => {
                let State::WaitingForPicker {
                    direction,
                    buffered_rx,
                    ..
                } = std::mem::replace(&mut self.state, State::Idle)
                else {
                    return Vec::new();
                };
                self.detector.reset();
                self.enter_cooldown(now);
                let _ = self.abort_tx.send(CAN_ABORT.to_vec());
                let cancelled = ZmodemOutcome::Cancelled { direction };
                let _ = self.events_tx.send(ZmodemBridgeEvent::Finished(cancelled));
                buffered_rx
            }
            State::Transferring { cancel, .. } => {
                cancel.store(true, Ordering::Release);
                Vec::new()
            }
        }
    }

    /// 关闭会话时中止任何挂起的 ZMODEM 传输（不写对端，仅通知工作线程尽快清理临时文件并退出）。
    pub fn shutdown(&mut self) {
        match &self.state {
            State::Idle => {}
            State::Prompting { .. } | State::WaitingForPicker { .. } => {
                self.state = State::Idle;
                self.detector.reset();
            }
            State::Transferring { cancel, .. } => {
                cancel.store(true, Ordering::Release);
            }
        }
    }

    /// 工作线程结束后收尾：切回空闲并归还剩余字节（含工作线程退出后到达的字节），同时发 `Finished` 事件。
    pub fn finish_worker(&mut self, done: WorkerDone) -> Vec<u8> {
        let mut leftover = done.leftover;
        if let State::Transferring { post_worker_rx, .. } =
            std::mem::replace(&mut self.state, State::Idle)
        {
            leftover.extend_from_slice(&post_worker_rx);
        }
        // 接收成功时远端 sz 最后会发 "OO"；链路往返慢（远距离、串口）时它可能在工作线程等完之后才到，
        // 这里还在剩余字节开头就去掉，别把它印到终端上。
        if matches!(
            done.outcome,
            ZmodemOutcome::Succeeded {
                direction: ZmodemDirection::Receive,
                ..
            }
        ) && leftover.starts_with(b"OO")
        {
            leftover.drain(..2);
        }
        self.detector.reset();
        if matches!(done.outcome, ZmodemOutcome::Cancelled { .. }) {
            self.enter_cooldown(Instant::now());
        }
        let _ = self
            .events_tx
            .send(ZmodemBridgeEvent::Finished(done.outcome));
        leftover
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
            post_worker_rx: Vec::new(),
        };

        let config = self.config.clone();
        let out_tx = self.out_tx.clone();
        let abort_tx = self.abort_tx.clone();
        let events_tx = self.events_tx.clone();
        let builder = std::thread::Builder::new().name("zeeterm-zmodem".to_owned());
        let spawned = builder.spawn(move || {
            let io = WorkerIo {
                rx_rx,
                out_tx,
                abort_tx,
                events_tx,
                cancel,
                config,
                reader: FrameReader::new(),
                last_data_progress_at: Instant::now(),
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
            let _ = self.abort_tx.send(CAN_ABORT.to_vec());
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

fn prepend_bytes(mut prefix: Vec<u8>, bytes: Vec<u8>) -> Vec<u8> {
    if prefix.is_empty() {
        bytes
    } else {
        prefix.extend_from_slice(&bytes);
        prefix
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendStop {
    Cancelled,
    Timeout,
    IdleTimeout,
    Disconnected,
}

struct WorkerIo {
    rx_rx: mpsc::Receiver<Vec<u8>>,
    out_tx: tokio_mpsc::Sender<Vec<u8>>,
    abort_tx: tokio_mpsc::UnboundedSender<Vec<u8>>,
    events_tx: tokio_mpsc::UnboundedSender<ZmodemBridgeEvent>,
    cancel: Arc<AtomicBool>,
    config: ZmodemConfig,
    reader: FrameReader,
    /// 最近一次出现真实数据进展的时间（有效写盘字节增加、对端确认/推进发送偏移或完成文件）。
    /// 握手/重试/重复帧不刷新该时间，从而既不掐断串口长传输，也不会放宽握手与协商超时。
    last_data_progress_at: Instant,
    last_progress_at: Instant,
    last_progress_bytes: u64,
}

impl WorkerIo {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn mark_data_progress(&mut self) {
        self.last_data_progress_at = Instant::now();
    }

    fn remaining_idle(&self) -> Option<Duration> {
        let elapsed = self.last_data_progress_at.elapsed();
        if elapsed >= self.config.idle_progress_timeout {
            None
        } else {
            Some(self.config.idle_progress_timeout - elapsed)
        }
    }

    /// 带取消检测和超时的发送循环，通道满时不会永久阻塞。
    fn send_bytes(&self, mut bytes: Vec<u8>) -> Result<(), SendStop> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(idle_rem) = self.remaining_idle() else {
            return Err(SendStop::IdleTimeout);
        };
        let deadline = Instant::now() + self.config.header_timeout.min(idle_rem);
        loop {
            if self.is_cancelled() {
                return Err(SendStop::Cancelled);
            }
            if self.remaining_idle().is_none() {
                return Err(SendStop::IdleTimeout);
            }
            match self.out_tx.try_send(bytes) {
                Ok(()) => return Ok(()),
                Err(tokio_mpsc::error::TrySendError::Closed(_)) => {
                    return Err(SendStop::Disconnected);
                }
                Err(tokio_mpsc::error::TrySendError::Full(returned)) => {
                    bytes = returned;
                    let now = Instant::now();
                    if now >= deadline {
                        return if self.remaining_idle().is_none() {
                            Err(SendStop::IdleTimeout)
                        } else {
                            Err(SendStop::Timeout)
                        };
                    }
                    let wait = (deadline - now).min(SEND_POLL_WAIT);
                    std::thread::sleep(wait);
                }
            }
        }
    }

    fn send_stop_outcome(&self, direction: ZmodemDirection, stop: SendStop) -> ZmodemOutcome {
        match stop {
            SendStop::Cancelled => {
                self.send_abort();
                ZmodemOutcome::Cancelled { direction }
            }
            SendStop::IdleTimeout => {
                self.send_abort();
                ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::IdleTimeout,
                }
            }
            SendStop::Timeout => {
                self.send_abort();
                ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::WriteFailed,
                }
            }
            SendStop::Disconnected => ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::Disconnected,
            },
        }
    }

    /// 通过独立高优先级中止通道发送 `CAN_ABORT`，通道满时也绝不丢弃。
    fn send_abort(&self) {
        let _ = self.abort_tx.send(CAN_ABORT.to_vec());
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
        let Some(idle_rem) = self.remaining_idle() else {
            return Err(ReadStop::IdleTimeout);
        };
        let effective = timeout.min(idle_rem);
        let deadline = Instant::now() + effective;
        loop {
            if self.is_cancelled() {
                return Err(ReadStop::Cancelled);
            }
            if self.remaining_idle().is_none() {
                return Err(ReadStop::IdleTimeout);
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
                return if self.remaining_idle().is_none() {
                    Err(ReadStop::IdleTimeout)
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
        let Some(idle_rem) = self.remaining_idle() else {
            return Err(ReadStop::IdleTimeout);
        };
        let effective = timeout.min(idle_rem);
        let deadline = Instant::now() + effective;
        loop {
            if self.is_cancelled() {
                return Err(ReadStop::Cancelled);
            }
            if self.remaining_idle().is_none() {
                return Err(ReadStop::IdleTimeout);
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
                return if self.remaining_idle().is_none() {
                    Err(ReadStop::IdleTimeout)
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
    IdleTimeout,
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

    if let Err(stop) = io.send_bytes(zrinit.encode_hex()) {
        let outcome = io.send_stop_outcome(direction, stop);
        return io.finish_with_leftover(outcome);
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
        if io.remaining_idle().is_none() {
            if let Some(part) = current.take() {
                part.cleanup();
            }
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::IdleTimeout,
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
            Err(ReadStop::IdleTimeout) => {
                if let Some(part) = current.take() {
                    part.cleanup();
                }
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::IdleTimeout,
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
                if let Err(stop) = io.send_bytes(reply.encode_hex()) {
                    if let Some(part) = current.take() {
                        part.cleanup();
                    }
                    let outcome = io.send_stop_outcome(direction, stop);
                    return io.finish_with_leftover(outcome);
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
                if current.is_none() {
                    if let Err(stop) = io.send_bytes(zrinit.encode_hex()) {
                        let outcome = io.send_stop_outcome(direction, stop);
                        return io.finish_with_leftover(outcome);
                    }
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
                        if let Err(stop) =
                            io.send_bytes(ZHeader::with_pos(FrameType::Zack, 0).encode_hex())
                        {
                            if let Some(part) = current.take() {
                                part.cleanup();
                            }
                            let outcome = io.send_stop_outcome(direction, stop);
                            return io.finish_with_leftover(outcome);
                        }
                    }
                    Err(ReadStop::Cancelled | ReadStop::RemoteAbort) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                    }
                    Err(ReadStop::IdleTimeout) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::IdleTimeout,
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
                    Err(ReadStop::IdleTimeout) => {
                        if let Some(part) = current.take() {
                            part.cleanup();
                        }
                        io.send_abort();
                        return io.finish_with_leftover(ZmodemOutcome::Failed {
                            direction,
                            error: ZmodemError::IdleTimeout,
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
                        if let Err(stop) = io.send_bytes(zrpos) {
                            if let Some(part) = current.take() {
                                part.cleanup();
                            }
                            let outcome = io.send_stop_outcome(direction, stop);
                            return io.finish_with_leftover(outcome);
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
                            if !data.is_empty() {
                                io.mark_data_progress();
                            }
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
                            if end.expects_ack() {
                                if let Err(stop) = io.send_bytes(
                                    ZHeader::with_pos(FrameType::Zack, part.pos as u32)
                                        .encode_hex(),
                                ) {
                                    stream_err =
                                        Some((io.send_stop_outcome(direction, stop), false));
                                    break;
                                }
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
                        Err(ReadStop::IdleTimeout) => {
                            stream_err = Some((
                                ZmodemOutcome::Failed {
                                    direction,
                                    error: ZmodemError::IdleTimeout,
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
                    io.mark_data_progress();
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
                if let Err(stop) = io.send_bytes(zrinit.encode_hex()) {
                    let outcome = io.send_stop_outcome(direction, stop);
                    return io.finish_with_leftover(outcome);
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
                    // 一小段时间没收到不代表 "OO" 不会来：只在会话断开时提前结束，否则等到 deadline。
                    match io.rx_rx.recv_timeout(wait) {
                        Ok(chunk) => io.reader.push(&chunk),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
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
        if io.remaining_idle().is_none() {
            io.send_abort();
            return io.finish_with_leftover(ZmodemOutcome::Failed {
                direction,
                error: ZmodemError::IdleTimeout,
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
        if let Err(stop) = io.send_bytes(zfile_packet) {
            let outcome = io.send_stop_outcome(direction, stop);
            return io.finish_with_leftover(outcome);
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
                        if offset > 0 {
                            io.mark_data_progress();
                        }
                        break;
                    }
                    FrameType::Zskip => {
                        skip_file = true;
                        io.mark_data_progress();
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
                        if let Err(stop) = io.send_bytes(pkt) {
                            let outcome = io.send_stop_outcome(direction, stop);
                            return io.finish_with_leftover(outcome);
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
                            if let Err(stop) = io.send_bytes(resend) {
                                let outcome = io.send_stop_outcome(direction, stop);
                                return io.finish_with_leftover(outcome);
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
                        if let Err(stop) = io.send_bytes(resend) {
                            let outcome = io.send_stop_outcome(direction, stop);
                            return io.finish_with_leftover(outcome);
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
                Err(ReadStop::IdleTimeout) => {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::IdleTimeout,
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
                    if let Err(stop) = io.send_bytes(resend) {
                        let outcome = io.send_stop_outcome(direction, stop);
                        return io.finish_with_leftover(outcome);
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
        // 发送侧已推进的最高偏移：窗口模式下以对端确认的偏移为准，流式模式（remote_buf == 0）
        // 下以首次写入发送通道的最高偏移为准，重传旧偏移绝不重置无进展计时器。
        let mut confirmed_offset = offset;
        let mut streamed_high_water = offset;
        while !file_done {
            if io.is_cancelled() {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
            }
            if io.remaining_idle().is_none() {
                io.send_abort();
                return io.finish_with_leftover(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::IdleTimeout,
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
            if let Err(stop) = io.send_bytes(encode_header(
                &ZHeader::with_pos(FrameType::Zdata, offset as u32),
                use_crc32,
                esc_ctl,
            )) {
                let outcome = io.send_stop_outcome(direction, stop);
                return io.finish_with_leftover(outcome);
            }

            let mut window_sent = 0usize;
            let mut sent_any_subpacket = false;
            loop {
                if io.is_cancelled() {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Cancelled { direction });
                }
                if io.remaining_idle().is_none() {
                    io.send_abort();
                    return io.finish_with_leftover(ZmodemOutcome::Failed {
                        direction,
                        error: ZmodemError::IdleTimeout,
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
                            let new_pos = u64::from(hdr.pos());
                            if new_pos > confirmed_offset {
                                confirmed_offset = new_pos;
                                io.mark_data_progress();
                            }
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
                        FrameType::Zack => {
                            let ack_pos = u64::from(hdr.pos());
                            if ack_pos > confirmed_offset {
                                confirmed_offset = ack_pos;
                                io.mark_data_progress();
                            }
                        }
                        FrameType::Zskip => {
                            io.mark_data_progress();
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
                        if let Err(stop) = io.send_bytes(empty_end) {
                            let outcome = io.send_stop_outcome(direction, stop);
                            return io.finish_with_leftover(outcome);
                        }
                    }
                    // 文件已经发完，发 ZEOF。
                    let zeof = ZHeader::with_pos(FrameType::Zeof, offset as u32);
                    let pkt = encode_header(&zeof, use_crc32, esc_ctl);
                    if let Err(stop) = io.send_bytes(pkt) {
                        let outcome = io.send_stop_outcome(direction, stop);
                        return io.finish_with_leftover(outcome);
                    }
                    // 等远端 ZRINIT（或 ZRPOS 重传 / ZSKIP）。
                    match wait_after_eof(&mut io) {
                        EofReply::NextFile(next_init) => {
                            zrinit = next_init;
                            files_sent += 1;
                            total_bytes_sent = total_bytes_sent.saturating_add(offset);
                            io.mark_data_progress();
                            file_done = true;
                            break;
                        }
                        EofReply::Skip => {
                            io.mark_data_progress();
                            file_done = true;
                            break;
                        }
                        EofReply::Seek(new_pos) => {
                            if new_pos > confirmed_offset {
                                confirmed_offset = new_pos;
                                io.mark_data_progress();
                            }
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
                if let Err(stop) = io.send_bytes(pkt) {
                    let outcome = io.send_stop_outcome(direction, stop);
                    return io.finish_with_leftover(outcome);
                }
                if remote_buf == 0 && offset > streamed_high_water {
                    streamed_high_water = offset;
                    io.mark_data_progress();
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

                if end == SubpacketEnd::Zcrcw {
                    window_sent = 0;
                    // 受限窗口：仅在实际发出 ZCRCW（非文件末尾 ZCRCE）时等待 ZACK 或 ZRPOS。
                    match io.read_header(io.config.header_timeout) {
                        Ok((_, hdr)) => match hdr.kind {
                            FrameType::Zack => {
                                let ack_pos = u64::from(hdr.pos());
                                // 部分实现（含测试夹具）ZACK 填的是当前偏移或 0；只要确认到新进度即刷新计时。
                                let effective_ack = if ack_pos == 0 { offset } else { ack_pos };
                                if effective_ack > confirmed_offset {
                                    confirmed_offset = effective_ack;
                                    io.mark_data_progress();
                                }
                                break; // 下一轮重发 ZDATA(offset)
                            }
                            FrameType::Zrpos => {
                                let new_pos = u64::from(hdr.pos());
                                if new_pos > confirmed_offset {
                                    confirmed_offset = new_pos;
                                    io.mark_data_progress();
                                }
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
                        Err(ReadStop::IdleTimeout) => {
                            io.send_abort();
                            return io.finish_with_leftover(ZmodemOutcome::Failed {
                                direction,
                                error: ZmodemError::IdleTimeout,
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
    if let Err(stop) = io.send_bytes(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex()) {
        let outcome = io.send_stop_outcome(direction, stop);
        return io.finish_with_leftover(outcome);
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
            Err(ReadStop::IdleTimeout) => {
                return EofReply::Stop(ZmodemOutcome::Failed {
                    direction,
                    error: ZmodemError::IdleTimeout,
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
        let (a_abort_tx, _a_abort_rx) = tokio_mpsc::unbounded_channel();
        let (b_to_a_tx, mut b_to_a_rx) = tokio_mpsc::channel::<Vec<u8>>(64);
        let (b_abort_tx, _b_abort_rx) = tokio_mpsc::unbounded_channel();
        let (a_ev_tx, mut a_ev_rx) = tokio_mpsc::unbounded_channel();
        let (b_ev_tx, mut b_ev_rx) = tokio_mpsc::unbounded_channel();

        let mut receiver_bridge =
            ZmodemBridge::new(ZmodemConfig::default(), a_to_b_tx, a_abort_tx, a_ev_tx);
        let mut sender_bridge =
            ZmodemBridge::new(ZmodemConfig::default(), b_to_a_tx, b_abort_tx, b_ev_tx);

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
            .worker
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
            .worker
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
    async fn cancelling_prompt_does_not_send_can_and_cancelling_picker_returns_buffer_and_sends_can(
    ) {
        let (out_tx, _out_rx) = tokio_mpsc::channel(8);
        let (abort_tx, mut abort_rx) = tokio_mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = tokio_mpsc::unbounded_channel();
        let mut bridge = ZmodemBridge::new(
            ZmodemConfig {
                cooldown: Duration::ZERO,
                ..Default::default()
            },
            out_tx,
            abort_tx,
            ev_tx,
        );

        // 1. 卡片展示期间（尚未点「选择…」）：不吞输出，忽略/取消不发 CAN。
        let zrinit = ZHeader::zrinit(CANFDX | CANFC32, 0).encode_hex();
        let _ = bridge.feed_rx(zrinit.clone());
        assert!(bridge.is_active());
        assert!(!bridge.is_capturing());
        let FeedAction::Pass { bytes, .. } = bridge.feed_rx(b"normal output".to_vec()) else {
            panic!("卡片期间不能吞终端输出");
        };
        assert_eq!(bytes, b"normal output");

        let returned = bridge.cancel();
        assert!(returned.is_empty());
        assert!(!bridge.is_active());
        assert!(
            abort_rx.try_recv().is_err(),
            "卡片未确认前取消绝不能往远端发 CAN"
        );
        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        assert!(events.contains(&ZmodemBridgeEvent::OfferDismissed {
            direction: ZmodemDirection::Send,
        }));

        // 2. 点击「选择…」进入选择框后取消：归还缓冲输出并经高优先级通道发 CAN_ABORT。
        let _ = bridge.feed_rx(zrinit);
        let _ = bridge.handle_command(ZmodemCommand::BeginPicker);
        assert!(bridge.is_capturing());
        assert_eq!(
            bridge.feed_rx(b"buffered while picker open".to_vec()),
            FeedAction::Consumed
        );
        let action = bridge.handle_command(ZmodemCommand::Cancel);
        assert_eq!(action.pass_through, b"buffered while picker open");
        assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
        let mut events = Vec::new();
        while let Ok(ev) = ev_rx.try_recv() {
            events.push(ev);
        }
        assert!(
            events.contains(&ZmodemBridgeEvent::Finished(ZmodemOutcome::Cancelled {
                direction: ZmodemDirection::Send,
            }))
        );
    }
}
