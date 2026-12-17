//! ZMODEM 回归测试（逐条覆盖 7 项必须修改与建议项）及真实 `lrzsz` 线缆协议回放测试。

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc as tokio_mpsc;

use super::frame::{
    encode_subpacket, format_zfile_info, FrameReader, FrameType, ReadHeaderOutcome,
    ReadSubpacketOutcome, SubpacketEnd, ZHeader, CANFC32, CANFDX, CANOVIO, CAN_ABORT,
};
use super::{
    FeedAction, ZmodemBridge, ZmodemBridgeEvent, ZmodemCommand, ZmodemConfig, ZmodemDirection,
    ZmodemError, ZmodemOutcome,
};

type TestBridgeParts = (
    ZmodemBridge,
    tokio_mpsc::Receiver<Vec<u8>>,
    tokio_mpsc::UnboundedReceiver<Vec<u8>>,
    tokio_mpsc::UnboundedReceiver<ZmodemBridgeEvent>,
);

fn test_bridge(config: ZmodemConfig, out_cap: usize) -> TestBridgeParts {
    let (out_tx, out_rx) = tokio_mpsc::channel(out_cap);
    let (abort_tx, abort_rx) = tokio_mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = tokio_mpsc::unbounded_channel();
    (
        ZmodemBridge::new(config, out_tx, abort_tx, ev_tx),
        out_rx,
        abort_rx,
        ev_rx,
    )
}

/// 构造 `ZFILE` 头 + 子包（默认 CRC-32 二进制头，贴合 `lrzsz` `sz` 线缆格式）。
fn build_zfile_wire(name: &str, size: Option<u64>, files_remaining: usize) -> Vec<u8> {
    let hdr = ZHeader::new(FrameType::Zfile, [0, 0, 0, 0]).encode_bin32(false);
    let payload = match size {
        Some(sz) => format_zfile_info(name, sz, 0o14654321000, files_remaining, sz),
        None => {
            let mut v = name.as_bytes().to_vec();
            v.push(0);
            v
        }
    };
    let sub = encode_subpacket(&payload, SubpacketEnd::Zcrcw, true, false);
    let mut out = hdr;
    out.extend_from_slice(&sub);
    out
}

/// 等待对端发来指定类型的帧头（从 `rx` 增量读取，跳过前面无关帧）。
async fn recv_header(
    rx: &mut tokio_mpsc::Receiver<Vec<u8>>,
    reader: &mut FrameReader,
    timeout: Duration,
) -> ZHeader {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match reader.try_read_header() {
            ReadHeaderOutcome::Header(_, hdr) => return hdr,
            ReadHeaderOutcome::NeedMore => {}
            other => panic!("意外帧头结果：{other:?}"),
        }
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "等待远端帧头超时");
        let chunk = tokio::time::timeout(rem, rx.recv())
            .await
            .expect("等待通道超时")
            .expect("通道提前关闭");
        reader.push(&chunk);
    }
}

/// 阻塞项 #1：带合法 CRC 的伪邀请只进入 Prompting（不吞输出、不自动开始传输），
/// 忽略后不发 CAN、进入冷却期（冷却期内再发邀请照常透传），「本会话忽略」永久停用检测。
#[tokio::test]
async fn blocking1_valid_crc_fake_invite_prompts_without_swallowing_and_respects_cooldown_and_disable(
) {
    let cfg = ZmodemConfig {
        cooldown: Duration::from_millis(80),
        ..Default::default()
    };
    let (mut bridge, _out_rx, mut abort_rx, mut ev_rx) = test_bridge(cfg, 16);

    // 合法 CRC=0 的 ZRQINIT（审核意见原文中的复现载荷）。
    let fake_invite = b"**\x18B00000000000000\r\n\x11".to_vec();
    let FeedAction::Pass { bytes, offer } = bridge.feed_rx(fake_invite.clone()) else {
        panic!("卡片阶段不应吞输出");
    };
    assert!(bytes.is_empty());
    assert_eq!(offer, Some(ZmodemDirection::Receive));
    assert!(!bridge.is_capturing(), "用户点击前绝不能接管输出");

    // 卡片显示期间后续输出必须原样透传给终端。
    let FeedAction::Pass { bytes, offer } = bridge.feed_rx(b"shell still alive\r\n".to_vec())
    else {
        panic!("卡片显示期间吞掉了终端输出");
    };
    assert_eq!(bytes, b"shell still alive\r\n");
    assert_eq!(offer, None);

    // 点击「忽略」：不发 CAN，进入冷却期。
    let action = bridge.handle_command(ZmodemCommand::Dismiss);
    assert!(action.worker.is_none());
    assert!(action.pass_through.is_empty());
    assert!(abort_rx.try_recv().is_err(), "忽略卡片绝不能发送 CAN");
    assert!(!bridge.is_active());

    // 冷却期内再次收到伪邀请：不弹卡片，邀请字节照常透传到终端，不吞。
    let FeedAction::Pass { bytes, offer } = bridge.feed_rx(fake_invite.clone()) else {
        panic!("冷却期内不应吞输出");
    };
    assert_eq!(bytes, fake_invite);
    assert_eq!(offer, None);
    assert!(!bridge.is_active());

    // 冷却期结束后可重新触发。
    tokio::time::sleep(Duration::from_millis(100)).await;
    let FeedAction::Pass { offer, .. } = bridge.feed_rx(fake_invite.clone()) else {
        panic!("冷却结束后应再次进入提示状态");
    };
    assert_eq!(offer, Some(ZmodemDirection::Receive));

    // 「本会话忽略 ZMODEM」：不发 CAN，永久停用本会话检测。
    let _ = bridge.handle_command(ZmodemCommand::DisableForSession);
    assert!(bridge.is_disabled());
    assert!(abort_rx.try_recv().is_err(), "卡片上点本会话忽略不应发 CAN");
    let FeedAction::Pass { bytes, offer } = bridge.feed_rx(fake_invite.clone()) else {
        panic!("禁用后不应吞输出");
    };
    assert_eq!(bytes, fake_invite);
    assert_eq!(offer, None);

    let mut dismissed_count = 0usize;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, ZmodemBridgeEvent::OfferDismissed { .. }) {
            dismissed_count += 1;
        }
    }
    assert_eq!(dismissed_count, 2);
}

/// 建议项 #1：卡片等待超时不发 CAN 并进入冷却；打开选择框后超时归还缓冲、发 CAN 并进入冷却。
#[tokio::test]
async fn waiting_timeouts_behave_distinctly_for_prompt_vs_picker() {
    let cfg = ZmodemConfig {
        wait_timeout: Duration::from_millis(40),
        cooldown: Duration::ZERO,
        ..Default::default()
    };
    let (mut bridge, _out_rx, mut abort_rx, mut ev_rx) = test_bridge(cfg, 8);
    let invite = ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex();

    // 1. Prompting 超时：不发 CAN，发 OfferDismissed。
    let _ = bridge.feed_rx(invite.clone());
    tokio::time::sleep(Duration::from_millis(60)).await;
    let returned = bridge.check_timeout();
    assert!(returned.is_empty());
    assert!(!bridge.is_active());
    assert!(abort_rx.try_recv().is_err());
    let mut saw_dismissed = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, ZmodemBridgeEvent::OfferDismissed { .. }) {
            saw_dismissed = true;
        }
    }
    assert!(saw_dismissed);

    // 2. WaitingForPicker 超时：归还 buffered_rx、发 CAN_ABORT、发 Finished(Cancelled)。
    let _ = bridge.feed_rx(invite);
    let _ = bridge.handle_command(ZmodemCommand::BeginPicker);
    assert_eq!(bridge.feed_rx(b"held bytes".to_vec()), FeedAction::Consumed);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let returned = bridge.check_timeout();
    assert_eq!(returned, b"held bytes");
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
}

/// 阻塞项 #2a：远端发送数据超过 ZFILE 声明的 size，立即中止、删临时文件并返回结构化错误。
#[tokio::test]
async fn blocking2_receiver_aborts_and_cleans_up_when_exceeding_declared_size() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 声明 size=10，实际发 32 字节。
    bridge.feed_rx(build_zfile_wire("lie.bin", Some(10), 1));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrpos);

    let mut data_pkt = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    data_pkt.extend_from_slice(&encode_subpacket(
        &[0xAB; 32],
        SubpacketEnd::Zcrce,
        true,
        false,
    ));
    bridge.feed_rx(data_pkt);

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::ExceededDeclaredSize {
                name: "lie.bin".to_owned(),
                declared: 10,
            },
        }
    );
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
    assert_eq!(
        std::fs::read_dir(dst.path()).expect("dir").count(),
        0,
        "中止后不能残留临时文件或目标文件"
    );
}

/// 阻塞项 #2b：ZFILE 未声明 size 时，超过硬上限（测试用 256 字节配置）中止并清理临时文件。
#[tokio::test]
async fn blocking2_receiver_aborts_when_unknown_size_exceeds_hard_limit() {
    let dst = tempfile::tempdir().expect("dst");
    let cfg = ZmodemConfig {
        unknown_size_limit: 256,
        ..Default::default()
    };
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(cfg, 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(build_zfile_wire("nosize.bin", None, 1));
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;

    let mut data_pkt = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    data_pkt.extend_from_slice(&encode_subpacket(
        &[0x55; 300],
        SubpacketEnd::Zcrce,
        true,
        false,
    ));
    bridge.feed_rx(data_pkt);

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::ExceededUnknownSizeLimit {
                name: "nosize.bin".to_owned(),
                limit: 256,
            },
        }
    );
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
    assert_eq!(std::fs::read_dir(dst.path()).expect("dir").count(), 0);
}

/// 阻塞项 #2c：ZEOF 位置等于已写字节但与 ZFILE 声明的 size 不符时中止并删临时文件。
#[tokio::test]
async fn blocking2_receiver_aborts_on_zeof_size_mismatch() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(build_zfile_wire("short.bin", Some(100), 1));
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;

    let mut pkt = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    pkt.extend_from_slice(&encode_subpacket(
        &[0x11; 40],
        SubpacketEnd::Zcrce,
        true,
        false,
    ));
    pkt.extend_from_slice(&ZHeader::with_pos(FrameType::Zeof, 40).encode_bin32(false));
    bridge.feed_rx(pkt);

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::SizeMismatch {
                name: "short.bin".to_owned(),
                expected: 100,
                actual: 40,
            },
        }
    );
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
    assert_eq!(std::fs::read_dir(dst.path()).expect("dir").count(), 0);
}

/// 建议项：超过 4 GiB 的文件在 ZFILE 开头立刻拒绝。
#[tokio::test]
async fn receiver_rejects_4gib_file_upfront() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    let four_gib = u64::from(u32::MAX) + 1;
    bridge.feed_rx(build_zfile_wire("huge.iso", Some(four_gib), 1));

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::FileTooLarge {
                name: "huge.iso".to_owned(),
                size: four_gib,
            },
        }
    );
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
}

/// 阻塞项 #4：方向不符或重复的 Accept 命令绝不能把当前状态清回 Idle 或破坏正在进行的传输。
#[tokio::test]
async fn blocking4_mismatched_and_duplicate_accept_never_clobbers_state() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    // 收到 Receive 邀请。
    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    assert!(bridge.is_active());

    // 误发 AcceptSend（方向不符）：不能清掉 Prompting(Receive)！
    let bad = bridge.handle_command(ZmodemCommand::AcceptSend(vec![PathBuf::from("nope")]));
    assert!(bad.worker.is_none());
    assert!(bridge.is_active(), "方向不符的 Accept 不能清空等待状态");

    // 紧接着正常的 AcceptReceive 仍应成功启动工作线程。
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("合法的 AcceptReceive 应正常启动");
    assert!(bridge.is_capturing());

    // 传输进行中再发重复 AcceptReceive 和错向 AcceptSend：必须忽略，不能中断传输。
    let dup = bridge.handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()));
    assert!(dup.worker.is_none());
    let wrong = bridge.handle_command(ZmodemCommand::AcceptSend(vec![PathBuf::from("nope")]));
    assert!(wrong.worker.is_none());
    assert!(
        bridge.is_capturing(),
        "重复/错向 Accept 不能把 Transferring 抹成 Idle"
    );

    // 验证原本的传输仍能顺利走完 ZFIN。
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    bridge.feed_rx(b"OO".to_vec());

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Receive,
            files: 0,
            bytes: 0,
        }
    );
}

/// 阻塞项 #5：出站通道满时（模拟远端不读）取消传输仍然及时生效，且 `CAN_ABORT` 通过独立高优先级通道送达。
#[tokio::test]
async fn blocking5_cancel_unblocks_full_output_channel_and_delivers_can_abort() {
    let src = tempfile::tempdir().expect("src");
    let big_file = src.path().join("payload.bin");
    std::fs::write(&big_file, vec![0x42u8; 256 * 1024]).expect("write");

    // 出站通道容量仅 1，故意不去消费它，让发送工作线程在 send_bytes 里撞满。
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 1);
    let zrinit = ZHeader::zrinit(CANFDX | CANOVIO | CANFC32, 0).encode_hex();
    let _ = bridge.feed_rx(zrinit);
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptSend(vec![big_file]))
        .worker
        .expect("sender worker");

    // 只收掉第一个 ZFILE 包并回 ZRPOS(0)，让工作线程开始狂写数据块填满 capacity=1 的 out_tx。
    let _zfile = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
        .await
        .expect("zfile")
        .expect("chunk");
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zrpos, 0).encode_hex());

    // 等一下让工作线程把容量 1 的 out_tx 塞满并进入 send_bytes 轮询等待。
    tokio::time::sleep(Duration::from_millis(80)).await;
    // 现在不去消费 out_rx，直接取消！
    bridge.cancel();

    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("通道满时取消绝不能永久卡住")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Cancelled {
            direction: ZmodemDirection::Send,
        }
    );
    // 哪怕 out_rx 仍然满着，CAN_ABORT 也必须通过高优先级 abort_rx 送达。
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
}

/// 建议项：工作线程退出后、`finish_worker` 调用前到达的数据（如提示符）不能被 `rx_tx.send` 丢掉。
#[tokio::test]
async fn post_worker_bytes_arriving_before_finish_worker_are_preserved() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(b"OO".to_vec());

    // 等工作线程真正退出（此时工作线程里的 rx_rx 已经 drop）。
    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("worker exit")
        .expect("oneshot");
    // 在 finish_worker 之前又来了 shell 提示符字节。
    assert_eq!(
        bridge.feed_rx(b"alice@box:~$ ".to_vec()),
        FeedAction::Consumed
    );
    let leftover = bridge.finish_worker(done);
    assert_eq!(leftover, b"alice@box:~$ ");
}

/// 建议项：远端驱动的循环（反复 ZRQINIT / ZCRC）必须计入重试次数，且总超时生效。
#[tokio::test]
async fn remote_driven_loops_enforce_retry_limit_and_idle_timeout() {
    // 1. 接收端收到超过 max_retries 的反复 ZRQINIT -> TooManyRetries（握手阶段仍严格受重试限制）。
    let dst = tempfile::tempdir().expect("dst");
    let cfg = ZmodemConfig {
        max_retries: 2,
        ..Default::default()
    };
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(cfg, 32);
    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");
    let _ = out_rx.recv().await;
    for _ in 0..4 {
        bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    }
    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::TooManyRetries,
        }
    );

    // 2. 无进展超时生效：远端一直静默，在 idle_progress_timeout 后中止。
    let cfg = ZmodemConfig {
        header_timeout: Duration::from_secs(10),
        idle_progress_timeout: Duration::from_millis(120),
        ..Default::default()
    };
    let (mut bridge, _out_rx, _abort_rx, _ev_rx) = test_bridge(cfg, 16);
    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");
    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("idle timeout exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::IdleTimeout,
        }
    );
}

#[tokio::test]
async fn receive_steady_progress_survives_past_idle_timeout_without_abort() {
    // 持续有有效写盘进展时，即使总耗时远超 idle_progress_timeout（例如慢速串口长传输）也不中止。
    let dst = tempfile::tempdir().expect("dst");
    let idle = Duration::from_millis(120);
    let cfg = ZmodemConfig {
        header_timeout: Duration::from_secs(5),
        idle_progress_timeout: idle,
        ..Default::default()
    };
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(cfg, 32);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    let chunks = 6usize;
    let chunk = vec![b'A'; 64];
    let total_size = (chunks * chunk.len()) as u64;
    bridge.feed_rx(build_zfile_wire("slow_serial.bin", Some(total_size), 1));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrpos);

    bridge.feed_rx(ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false));
    let started = std::time::Instant::now();
    for i in 0..chunks {
        tokio::time::sleep(Duration::from_millis(45)).await;
        let end = if i + 1 == chunks {
            SubpacketEnd::Zcrce
        } else {
            SubpacketEnd::Zcrcg
        };
        bridge.feed_rx(encode_subpacket(&chunk, end, true, false));
    }
    assert!(
        started.elapsed() > idle * 2,
        "测试总耗时应超过 2 倍 idle_progress_timeout，实际 {:?}",
        started.elapsed()
    );

    bridge.feed_rx(ZHeader::with_pos(FrameType::Zeof, total_size as u32).encode_bin32(false));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    bridge.feed_rx(b"OO".to_vec());

    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("worker finished")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Receive,
            files: 1,
            bytes: total_size,
        }
    );
    assert_eq!(
        std::fs::read(dst.path().join("slow_serial.bin")).expect("saved"),
        vec![b'A'; total_size as usize]
    );
}

#[tokio::test]
async fn send_windowed_steady_progress_survives_past_idle_timeout_without_abort() {
    // 窗口发送模式下，对端持续用 ZACK 确认新偏移，即使总耗时超过 2 倍 idle_progress_timeout 也不中止。
    let src = tempfile::tempdir().expect("src");
    let file_path = src.path().join("windowed.bin");
    let payload = vec![0x5Au8; 8 * 1024];
    std::fs::write(&file_path, &payload).expect("write");

    // 每个窗口停顿 80ms，远小于 200ms 的无进展超时；8 个窗口里有 7 次停顿（最后一块以 ZCRCE 结尾不等确认），
    // 总耗时约 560ms，稳稳超过 2 倍超时，CI 机器再快也不会擦边。
    let idle = Duration::from_millis(200);
    let cfg = ZmodemConfig {
        header_timeout: Duration::from_secs(5),
        idle_progress_timeout: idle,
        ..Default::default()
    };
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(cfg, 64);
    let mut wire = FrameReader::new();

    // 远端 ZRINIT 声明窗口大小为 1024 字节（小端 0x0400）。
    let remote_zrinit = ZHeader::new(
        FrameType::Zrinit,
        [0x00, 0x04, 0, CANFDX | CANOVIO | CANFC32],
    );
    let _ = bridge.feed_rx(remote_zrinit.encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptSend(vec![file_path]))
        .worker
        .expect("worker");

    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfile);
    let _ = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zrpos, 0).encode_hex());

    let mut received = Vec::new();
    let started = std::time::Instant::now();
    loop {
        let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
        match hdr.kind {
            FrameType::Zdata => {
                let (data, end) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
                received.extend_from_slice(&data);
                if end == SubpacketEnd::Zcrcw {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    bridge.feed_rx(
                        ZHeader::with_pos(FrameType::Zack, received.len() as u32).encode_hex(),
                    );
                }
            }
            FrameType::Zeof => {
                assert_eq!(u64::from(hdr.pos()), payload.len() as u64);
                bridge.feed_rx(remote_zrinit.encode_hex());
                break;
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert!(
        started.elapsed() > idle * 2,
        "窗口发送测试总耗时应超过 2 倍 idle_progress_timeout，实际 {:?}",
        started.elapsed()
    );

    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());

    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("worker finished")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Send,
            files: 1,
            bytes: payload.len() as u64,
        }
    );
    assert_eq!(received, payload);
}

#[tokio::test]
async fn stalled_transfer_after_initial_progress_aborts_on_idle_timeout() {
    // 先写入一段有效数据刷新计时，之后对端停滞不再推进字节，到达 idle_progress_timeout 即中止并清理临时文件。
    let dst = tempfile::tempdir().expect("dst");
    let cfg = ZmodemConfig {
        header_timeout: Duration::from_secs(5),
        idle_progress_timeout: Duration::from_millis(120),
        ..Default::default()
    };
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(cfg, 32);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(ZHeader::with_pos(FrameType::Zrqinit, 0).encode_hex());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(build_zfile_wire("stalled.bin", Some(1024), 1));
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;

    // 写入前 16 字节（真实进展），之后静默不再发后续子包。
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false));
    bridge.feed_rx(encode_subpacket(
        &[b'x'; 16],
        SubpacketEnd::Zcrcg,
        true,
        false,
    ));

    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("stalled timeout exit")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Failed {
            direction: ZmodemDirection::Receive,
            error: ZmodemError::IdleTimeout,
        }
    );
    assert!(
        abort_rx.try_recv().is_ok(),
        "无进展超时中止时必须发送 CAN_ABORT"
    );
    let entries: Vec<_> = std::fs::read_dir(dst.path())
        .expect("read_dir")
        .collect::<Result<Vec<_>, _>>()
        .expect("entries");
    assert!(entries.is_empty(), "临时文件应已清理：{entries:?}");
}

/// lrzsz 回放（接收方向 `sz` -> 本机）：普通文件 + 0 字节文件 + 特殊字节（含 `@\r`）+ 传输中途落盘不覆盖 + 提示符归还。
#[tokio::test]
async fn lrzsz_sz_replay_receive_normal_empty_multifile_and_midtransfer_no_overwrite() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 32);
    let mut wire = FrameReader::new();

    // lrzsz `sz` 起始帧：`rz\r**\x18B00000000000000\r\n\x11`
    let FeedAction::Pass { bytes, offer } =
        bridge.feed_rx(b"rz\r**\x18B00000000000000\r\n\x11".to_vec())
    else {
        panic!("应触发 Receive");
    };
    assert_eq!(bytes, b"rz\r");
    assert_eq!(offer, Some(ZmodemDirection::Receive));

    let _ = bridge.handle_command(ZmodemCommand::BeginPicker);
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    // 1. 等客户端发出 ZRINIT。
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 2. 文件 1：普通文本 + 特殊字节（`@\r`、ZDLE、XON/XOFF），传输开始后在目标目录制造同名碰撞（阻塞项 #6）。
    let body1 = b"Hello lrzsz! @\r\n\x18\x11\x13end".to_vec();
    bridge.feed_rx(build_zfile_wire("notes.txt", Some(body1.len() as u64), 3));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrpos);
    assert_eq!(hdr.pos(), 0);

    // 传输进行中另一方创建了同名文件 `notes.txt`：落盘绝不能覆盖它！
    std::fs::write(dst.path().join("notes.txt"), b"keep-me").expect("seed mid-transfer");

    let mut f1 = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    f1.extend_from_slice(&encode_subpacket(&body1, SubpacketEnd::Zcrce, true, false));
    f1.extend_from_slice(
        &ZHeader::with_pos(FrameType::Zeof, body1.len() as u32).encode_bin32(false),
    );
    bridge.feed_rx(f1);
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 3. 文件 2：0 字节空文件（lrzsz 会发 ZDATA(0) + 空 ZCRCE 子包 + ZEOF(0)）。
    bridge.feed_rx(build_zfile_wire("empty.dat", Some(0), 2));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrpos);
    assert_eq!(hdr.pos(), 0);

    let mut f2 = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    f2.extend_from_slice(&encode_subpacket(&[], SubpacketEnd::Zcrce, true, false));
    f2.extend_from_slice(&ZHeader::with_pos(FrameType::Zeof, 0).encode_bin32(false));
    bridge.feed_rx(f2);
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 4. 文件 3：带双向控制字符的文件名（建议项：剥离 U+202E）。
    let body3 = b"safe-payload".to_vec();
    bridge.feed_rx(build_zfile_wire(
        "photo\u{202e}gpj.exe",
        Some(body3.len() as u64),
        1,
    ));
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrpos);
    let mut f3 = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    f3.extend_from_slice(&encode_subpacket(&body3, SubpacketEnd::Zcrce, true, false));
    f3.extend_from_slice(
        &ZHeader::with_pos(FrameType::Zeof, body3.len() as u32).encode_bin32(false),
    );
    bridge.feed_rx(f3);
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 5. ZFIN -> 客户端回 ZFIN -> sz 发 "OO" + 紧跟的 shell 提示符。
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    bridge.feed_rx(b"OOuser@server:~$ ".to_vec());

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("done")
        .expect("oneshot");
    let leftover = bridge.finish_worker(done);
    assert_eq!(leftover, b"user@server:~$ ");

    // 验证全部文件内容与不覆盖行为。
    assert_eq!(
        std::fs::read(dst.path().join("notes.txt")).expect("orig"),
        b"keep-me"
    );
    assert_eq!(
        std::fs::read(dst.path().join("notes (1).txt")).expect("f1"),
        body1
    );
    assert_eq!(
        std::fs::read(dst.path().join("empty.dat")).expect("f2"),
        b""
    );
    assert_eq!(
        std::fs::read(dst.path().join("photogpj.exe")).expect("f3"),
        body3
    );
}

/// lrzsz 回放（发送方向 本机 -> `rz`）：普通文件 + 忽略排队旧 ZRINIT + ZSKIP 跳过 + 0 字节文件发空 ZCRCE + ZFIN/OO。
#[tokio::test]
async fn lrzsz_rz_replay_send_normal_skip_empty_and_ignores_stale_zrinit() {
    let src = tempfile::tempdir().expect("src");
    let f1 = src.path().join("hello.txt");
    let f2 = src.path().join("skipme.txt");
    let f3 = src.path().join("zero.bin");
    std::fs::write(&f1, b"hello from zeeterm @\r!").expect("f1");
    std::fs::write(&f2, b"should be skipped").expect("f2");
    std::fs::write(&f3, b"").expect("f3");

    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 32);
    let mut wire = FrameReader::new();

    // lrzsz `rz` 发出的典型 ZRINIT。
    let zrinit_wire = b"rz waiting to receive.**\x18B0100000023be50\r\n\x11".to_vec();
    let FeedAction::Pass { bytes, offer } = bridge.feed_rx(zrinit_wire) else {
        panic!("应触发 Send");
    };
    assert_eq!(bytes, b"rz waiting to receive.");
    assert_eq!(offer, Some(ZmodemDirection::Send));

    let _ = bridge.handle_command(ZmodemCommand::BeginPicker);
    // 模拟用户在选择框犹豫期间，远端 `rz` 又重发了一条排在缓冲里的旧 ZRINIT！
    let stale_zrinit = ZHeader::zrinit(CANFDX | CANOVIO | CANFC32, 0).encode_hex();
    assert_eq!(bridge.feed_rx(stale_zrinit), FeedAction::Consumed);

    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptSend(vec![f1, f2, f3]))
        .worker
        .expect("sender");

    // 1. 收到文件 1 的 ZFILE + 元数据子包。
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfile);
    let (meta1, _) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    assert_eq!(super::frame::parse_zfile_info(&meta1).name, "hello.txt");

    // 给 ZRPOS(0)，并确认我们的发送端忽略了刚才排队的旧 ZRINIT，紧接着发的是 ZDATA(0) 而非重复 ZFILE！
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zrpos, 0).encode_hex());
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(
        hdr.kind,
        FrameType::Zdata,
        "排队旧 ZRINIT 必须被忽略，不能重发 ZFILE"
    );
    let (data1, end1) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    assert_eq!(data1, b"hello from zeeterm @\r!");
    assert_eq!(end1, SubpacketEnd::Zcrce);
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zeof);
    assert_eq!(hdr.pos(), 22);
    bridge.feed_rx(ZHeader::zrinit(CANFDX | CANOVIO | CANFC32, 0).encode_hex());

    // 2. 文件 2：远端回 ZSKIP（模拟远端已存在同名文件跳过）。
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfile);
    let (meta2, _) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    assert_eq!(super::frame::parse_zfile_info(&meta2).name, "skipme.txt");
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zskip, 0).encode_hex());

    // 3. 文件 3（0 字节）：必须先发 ZDATA(0) + 空 ZCRCE 子包，再发 ZEOF(0)！
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfile);
    let (meta3, _) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    let info3 = super::frame::parse_zfile_info(&meta3);
    assert_eq!(info3.name, "zero.bin");
    assert_eq!(info3.size, Some(0));
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zrpos, 0).encode_hex());

    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zdata);
    assert_eq!(hdr.pos(), 0);
    let (empty_data, empty_end) = read_subpacket_from(&mut out_rx, &mut wire, true).await;
    assert!(empty_data.is_empty(), "0 字节文件必须发送空数据子包");
    assert_eq!(empty_end, SubpacketEnd::Zcrce, "空子包必须以 ZCRCE 结尾");
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zeof);
    assert_eq!(hdr.pos(), 0);
    bridge.feed_rx(ZHeader::zrinit(CANFDX | CANOVIO | CANFC32, 0).encode_hex());

    // 4. ZFIN -> 远端回 ZFIN -> 发送端发 "OO" 并结束（实际发送 2 个文件、跳过 1 个）。
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());

    let done = tokio::time::timeout(Duration::from_secs(3), done_rx)
        .await
        .expect("done")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Succeeded {
            direction: ZmodemDirection::Send,
            files: 2,
            bytes: 22,
        }
    );
}

async fn read_subpacket_from(
    rx: &mut tokio_mpsc::Receiver<Vec<u8>>,
    reader: &mut FrameReader,
    use_crc32: bool,
) -> (Vec<u8>, SubpacketEnd) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match reader.try_read_subpacket(use_crc32) {
            ReadSubpacketOutcome::Subpacket { data, end } => return (data, end),
            ReadSubpacketOutcome::NeedMore => {}
            other => panic!("意外子包结果：{other:?}"),
        }
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "等待子包超时");
        let chunk = tokio::time::timeout(rem, rx.recv())
            .await
            .expect("超时")
            .expect("关闭");
        reader.push(&chunk);
    }
}

/// lrzsz 回放（接收中途取消）：部分写入后取消必须删除 `.zeeterm-part` 临时文件并经高优先级通道发 `CAN_ABORT`。
#[tokio::test]
async fn lrzsz_sz_replay_mid_transfer_cancel_cleans_up_part_file_and_sends_can() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, mut abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 16);
    let mut wire = FrameReader::new();

    let _ = bridge.feed_rx(b"rz\r**\x18B00000000000000\r\n\x11".to_vec());
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");

    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    bridge.feed_rx(build_zfile_wire("partial.bin", Some(4096), 1));
    let _ = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;

    // 写入第一块 1024 字节后等待下一块时取消。
    let mut pkt = ZHeader::with_pos(FrameType::Zdata, 0).encode_bin32(false);
    pkt.extend_from_slice(&encode_subpacket(
        &[0xCC; 1024],
        SubpacketEnd::Zcrcg,
        true,
        false,
    ));
    bridge.feed_rx(pkt);
    tokio::time::sleep(Duration::from_millis(50)).await;
    bridge.cancel();

    let done = tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .expect("done")
        .expect("oneshot");
    assert_eq!(
        done.outcome,
        ZmodemOutcome::Cancelled {
            direction: ZmodemDirection::Receive,
        }
    );
    assert_eq!(abort_rx.recv().await.as_deref(), Some(CAN_ABORT.as_slice()));
    assert_eq!(
        std::fs::read_dir(dst.path()).expect("dir").count(),
        0,
        "接收中途取消必须删干净 .zeeterm-part 临时文件"
    );
}

/// 远距离链路上 sz 的 "OO" 可能在接收线程等完之后才到：收尾时也不能把它印到终端上。
#[tokio::test]
async fn late_over_and_out_after_worker_exit_is_not_shown_on_terminal() {
    let dst = tempfile::tempdir().expect("dst");
    let (mut bridge, mut out_rx, _abort_rx, _ev_rx) = test_bridge(ZmodemConfig::default(), 32);
    let mut wire = FrameReader::new();

    let FeedAction::Pass { offer, .. } =
        bridge.feed_rx(b"rz\r**\x18B00000000000000\r\n\x11".to_vec())
    else {
        panic!("应触发 Receive");
    };
    assert_eq!(offer, Some(ZmodemDirection::Receive));
    let _ = bridge.handle_command(ZmodemCommand::BeginPicker);
    let done_rx = bridge
        .handle_command(ZmodemCommand::AcceptReceive(dst.path().to_path_buf()))
        .worker
        .expect("worker");
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zrinit);

    // 远端直接结束会话，但 "OO" 迟迟不到：接收线程等满后自行结束。
    bridge.feed_rx(ZHeader::with_pos(FrameType::Zfin, 0).encode_hex());
    let hdr = recv_header(&mut out_rx, &mut wire, Duration::from_secs(2)).await;
    assert_eq!(hdr.kind, FrameType::Zfin);
    let done = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .expect("done")
        .expect("oneshot");

    // 工作线程已退出、finish_worker 之前，"OO" 和提示符才到。
    assert_eq!(
        bridge.feed_rx(b"OOuser@server:~$ ".to_vec()),
        FeedAction::Consumed
    );
    let leftover = bridge.finish_worker(done);
    assert_eq!(leftover, b"user@server:~$ ");
}
