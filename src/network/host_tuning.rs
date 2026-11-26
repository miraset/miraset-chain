//! Host TCP settings the transport depends on (TODO 8.5.3 findings 36–37 and 46).
//!
//! Linux resets a connection's congestion window to its initial 10 segments after it idles
//! for one retransmission timeout (`net.ipv4.tcp_slow_start_after_idle=1`, the default). The
//! transport keeps one TCP stream per validator pair, and consensus traffic is bursty, so every
//! proposal started from about 290 KB/s at 50 ms RTT. In the 2026-11-18 WAN measurement this was
//! the cause of late proposals and of a lagging validator never catching up; with the setting
//! at 0 the node stayed within 5 blocks and 1 000 tx/s committed in full.
//!
//! CUBIC, the default congestion control on Linux, macOS and Windows, halves its rate on random
//! loss: at 150 ms RTT and 0.5 % loss one stream carries about 170 KB/s, and the devnet committed
//! 237 of 1 000 tx/s; with BBR it committed all of them (finding 46). Linux (and FreeBSD) offer
//! BBR for TCP; macOS does not, and Windows only an experimental, non-default BBRv2. So
//! validators are supported on Linux only (owner decision 2026-11-26); other systems are for
//! development.
//!
//! Both settings belong to the network namespace (one per container), so the node can only
//! report them.

const SLOW_START_AFTER_IDLE: &str = "/proc/sys/net/ipv4/tcp_slow_start_after_idle";
// Read only on Linux; other systems are unsupported for validators.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const CONGESTION_CONTROL: &str = "/proc/sys/net/ipv4/tcp_congestion_control";

/// Log a warning at start for each host TCP setting that slows validators down on WAN links.
pub(crate) fn warn_on_slow_host_tcp() {
    warn_if_slow_start_after_idle();
    warn_if_not_bbr();
}

/// Whether the contents of `tcp_slow_start_after_idle` mean the setting is on.
fn slow_start_after_idle_enabled(contents: &str) -> bool {
    contents.trim() != "0"
}

/// Whether the contents of `tcp_congestion_control` name BBR (any version: `bbr`, `bbr2`, ...).
// Used only on Linux (and in tests).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_bbr(contents: &str) -> bool {
    contents.trim().starts_with("bbr")
}

/// Silent where the setting cannot be read (not Linux, restricted `/proc`).
fn warn_if_slow_start_after_idle() {
    let Ok(contents) = std::fs::read_to_string(SLOW_START_AFTER_IDLE) else {
        return;
    };
    if slow_start_after_idle_enabled(&contents) {
        tracing::warn!(
            setting = "net.ipv4.tcp_slow_start_after_idle",
            value = contents.trim(),
            "TCP restarts slow start after idle: on WAN links validators fall behind; \
             set it to 0 for the node's network namespace (docs/devnet.md)"
        );
    }
}

/// Silent where the setting cannot be read (restricted `/proc`).
#[cfg(target_os = "linux")]
fn warn_if_not_bbr() {
    let Ok(contents) = std::fs::read_to_string(CONGESTION_CONTROL) else {
        return;
    };
    if !is_bbr(&contents) {
        tracing::warn!(
            setting = "net.ipv4.tcp_congestion_control",
            value = contents.trim(),
            "TCP congestion control is not BBR: on lossy WAN links proposals arrive late under \
             packet loss and throughput drops several times; set it to bbr for the node's network namespace \
             (docs/devnet.md)"
        );
    }
}

/// Validators are supported on Linux only: no TCP BBR on macOS, only an experimental one on Windows.
#[cfg(not(target_os = "linux"))]
fn warn_if_not_bbr() {
    tracing::warn!(
        os = std::env::consts::OS,
        "validators are supported on Linux only: without TCP BBR (macOS has none, Windows \
         only an experimental BBRv2) proposals arrive late on lossy WAN links; use this node for development (docs/devnet.md)"
    );
}

#[cfg(test)]
mod tests {
    use super::{is_bbr, slow_start_after_idle_enabled};

    #[test]
    fn only_zero_disables_slow_start_after_idle() {
        assert!(slow_start_after_idle_enabled("1\n"));
        assert!(!slow_start_after_idle_enabled("0\n"));
        assert!(!slow_start_after_idle_enabled("0"));
    }

    #[test]
    fn any_bbr_version_counts_as_bbr() {
        assert!(is_bbr("bbr\n"));
        assert!(is_bbr("bbr2"));
        assert!(!is_bbr("cubic\n"));
        assert!(!is_bbr("reno"));
        assert!(!is_bbr(""));
    }
}
