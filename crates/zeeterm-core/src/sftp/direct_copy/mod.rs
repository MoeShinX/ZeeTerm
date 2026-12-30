//! 两台 Linux 服务器之间的 rsync 直传（U80）。
//!
//! 本模块在 P1 阶段负责：
//! - 地址与登录用户名的白名单校验（拒绝 `-` 开头与危险字符，支持 IPv4 / 域名 / IPv6）；
//! - 临时 `0600` SSH 配置文件生成（安全参数在前，随后 `Include` 用户与系统配置，经 `ssh -F` 贯穿跳板机）；
//! - `ssh -G` 生效配置检查（含多级 `ProxyJump` 跳板机，出现 `ProxyCommand` 立即拒绝）；
//! - 先试「源推目标（A → B）」、再试「目标拉源（B ← A）」的方向与地址探测；
//! - 随机 `0600` 校验文件 + `/proc/sys/kernel/random/boot_id` 双重身份确认（防范内网地址重名与共享家目录）；
//! - 共用 30 秒总检测截止时间、随时可取消，以及 10 分钟内存缓存（任一端重连失效，命中缓存时仍重做身份确认）。

pub mod address;
pub mod probe;
pub mod ssh_config;

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::error::ZeetermError;
use crate::ssh::connection::ExecCapture;
use crate::ssh::{BoxFuture, Connection};

pub use address::{
    CandidateEndpoint, ValidatedAddress, candidate_endpoints, parse_ssh_connection_server,
    validate_address, validate_port, validate_username,
};
pub use probe::{
    DIRECT_CACHE_TTL, DIRECT_PROBE_BUDGET, DirectDirection, DirectEndpointSpec, DirectProbeOutcome,
    DirectProbeReport, DirectRoute, DirectRouteCache, DirectionAttempt, HostPrerequisites,
    RsyncVersion, classify_ssh_probe_error, confirm_route_identity, parse_rsync_version,
    probe_direct_route, probe_direct_route_with_budget, resolve_direct_route,
};
pub use ssh_config::{
    JumpHopSpec, SshEffectiveConfig, build_temp_ssh_config, parse_proxy_jump_chain,
    parse_ssh_g_output,
};

/// 直传检测脚本单次输出上限（64 KiB 足够容纳 `ssh -G` 与探测输出）。
pub const DIRECT_PROBE_STREAM_LIMIT: usize = 64 * 1024;

/// 直传在一台远端主机上执行探测与辅助脚本的抽象接口。
///
/// 生产环境直接由 [`Connection`] 实现（走 `sh -s` stdin 脚本，兼容 fish / csh 登录 shell）；
/// 单元测试使用纯内存假主机，无需连接真实服务器即可覆盖所有边界条件。
pub trait DirectHost: Send + Sync {
    /// ZeeTerm 连接该主机时的唯一服务器身份（`user@host:port`）。
    fn server_key(&self) -> &str;

    /// 当前连接实例的代号（重连换新连接后必须变化，用于使直传缓存失效）。
    fn connection_epoch(&self) -> u64;

    /// 连接是否已断开。
    fn is_closed(&self) -> bool;

    /// 在远端以 `sh -s`（不带 PTY）执行一段 POSIX sh 脚本，受 `wait` 与 `cancel` 约束。
    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>>;
}

impl DirectHost for Connection {
    fn server_key(&self) -> &str {
        self.identity().unwrap_or_default()
    }

    fn connection_epoch(&self) -> u64 {
        Connection::connection_epoch(self)
    }

    fn is_closed(&self) -> bool {
        Connection::is_closed(self)
    }

    fn exec_script<'a>(
        &'a self,
        script: &'a str,
        wait: Duration,
        cancel: &'a AtomicBool,
    ) -> BoxFuture<'a, Result<ExecCapture, ZeetermError>> {
        Box::pin(async move {
            self.exec_script_capture_cancellable(script, wait, DIRECT_PROBE_STREAM_LIMIT, cancel)
                .await
        })
    }
}
