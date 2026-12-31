//! Runtime-plane gauges as a tracing log line, sourced from the estate
//! `rt-kit` plane (ADR-0027/0028).
//!
//! ledger-api has no metrics endpoint, so a periodic sampler reads the
//! process's procfs/cgroupfs files through `rt-proc` and `rt-perf` and
//! emits one structured `runtime_metrics` line per interval instead.
//! Every source is optional: an unreadable file contributes no field to
//! the line, never a panic (L-1).

use std::time::Duration;

use obs_export::{MetricPoint, prometheus_text};
use rt_perf::{CgroupThrottle, Psi};
use rt_proc::{PageFaults, Pss, Rss};

/// The tracing target carrying the Prometheus text exposition.
pub const PROMETHEUS_TARGET: &str = "runtime_metrics_prometheus";

/// How often the sampler emits a line. Procfs reads are cheap
/// (`smaps_rollup` is the only non-trivial one).
const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);

/// Raw text of every source behind one sample; `None` means the source
/// could not be read.
#[derive(Debug, Default, Clone, Copy)]
struct RuntimeSources<'a> {
    /// `/proc/self/status` (memory lives here).
    status: Option<&'a str>,
    /// `/proc/self/smaps_rollup`.
    smaps_rollup: Option<&'a str>,
    /// `/proc/self/stat` (page faults live here).
    stat: Option<&'a str>,
    /// `/proc/pressure/cpu`.
    psi_cpu: Option<&'a str>,
    /// `/proc/pressure/memory`.
    psi_memory: Option<&'a str>,
    /// `/proc/pressure/io`.
    psi_io: Option<&'a str>,
    /// The current cgroup's `cpu.stat`.
    cgroup_cpu_stat: Option<&'a str>,
}

/// One parsed runtime sample. Every field is `Option`: `None` means the
/// source was absent or unparseable, and the log line omits that gauge.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RuntimeSample {
    rss_kb: Option<u64>,
    pss_kb: Option<u64>,
    uss_kb: Option<u64>,
    minor_faults: Option<u64>,
    major_faults: Option<u64>,
    psi_cpu_some_avg10: Option<u32>,
    psi_memory_some_avg10: Option<u32>,
    psi_memory_full_avg10: Option<u32>,
    psi_io_some_avg10: Option<u32>,
    psi_io_full_avg10: Option<u32>,
    cgroup_cpu_periods: Option<u64>,
    cgroup_cpu_throttled: Option<u64>,
    cgroup_cpu_throttled_usec: Option<u64>,
}

impl RuntimeSample {
    /// Parse one sample from source texts. Pure: no IO, so the fixture
    /// tests exercise exactly the daemon's parsing path.
    #[must_use]
    fn parse(sources: RuntimeSources<'_>) -> Self {
        let rss = sources.status.and_then(|text| Rss::parse_status(text).ok());
        let pss = sources
            .smaps_rollup
            .and_then(|text| Pss::parse_smaps_rollup(text).ok());
        let faults = sources
            .stat
            .and_then(|text| PageFaults::parse_stat(text).ok());
        let psi = |text: Option<&str>| text.and_then(|t| Psi::parse(t).ok());
        let psi_cpu = psi(sources.psi_cpu);
        let psi_memory = psi(sources.psi_memory);
        let psi_io = psi(sources.psi_io);
        let throttle = sources
            .cgroup_cpu_stat
            .and_then(|text| CgroupThrottle::parse_cpu_stat(text).ok());
        Self {
            rss_kb: rss.map(Rss::vm_rss_kb),
            pss_kb: pss.map(Pss::pss_kb),
            uss_kb: pss.map(Pss::uss_kb),
            minor_faults: faults.map(PageFaults::minor),
            major_faults: faults.map(PageFaults::major),
            psi_cpu_some_avg10: psi_cpu.map(|p| p.some().avg10()),
            psi_memory_some_avg10: psi_memory.map(|p| p.some().avg10()),
            psi_memory_full_avg10: psi_memory.and_then(Psi::full).map(rt_perf::PsiStall::avg10),
            psi_io_some_avg10: psi_io.map(|p| p.some().avg10()),
            psi_io_full_avg10: psi_io.and_then(Psi::full).map(rt_perf::PsiStall::avg10),
            cgroup_cpu_periods: throttle.map(CgroupThrottle::nr_periods),
            cgroup_cpu_throttled: throttle.map(CgroupThrottle::nr_throttled),
            cgroup_cpu_throttled_usec: throttle.map(CgroupThrottle::throttled_usec),
        }
    }

    /// Read one sample from the live process. Every unreadable source
    /// is `None`; nothing here can panic.
    #[must_use]
    fn read() -> Self {
        let status = std::fs::read_to_string(rt_proc::path::STATUS).ok();
        let smaps_rollup = std::fs::read_to_string(rt_proc::path::SMAPS_ROLLUP).ok();
        let stat = std::fs::read_to_string(rt_proc::path::STAT).ok();
        let psi_cpu = std::fs::read_to_string(rt_perf::path::PRESSURE_CPU).ok();
        let psi_memory = std::fs::read_to_string(rt_perf::path::PRESSURE_MEMORY).ok();
        let psi_io = std::fs::read_to_string(rt_perf::path::PRESSURE_IO).ok();
        let cgroup_cpu_stat = std::fs::read_to_string(rt_perf::path::CGROUP_CPU_STAT).ok();
        Self::parse(RuntimeSources {
            status: status.as_deref(),
            smaps_rollup: smaps_rollup.as_deref(),
            stat: stat.as_deref(),
            psi_cpu: psi_cpu.as_deref(),
            psi_memory: psi_memory.as_deref(),
            psi_io: psi_io.as_deref(),
            cgroup_cpu_stat: cgroup_cpu_stat.as_deref(),
        })
    }

    /// The gauge values this sample contributes, as `(name, value)`.
    /// `None` values contribute nothing.
    // display-only float: metrics gauge export, no money arithmetic
    #[allow(clippy::cast_precision_loss)] // KiB and fault counts are far below 2^53
    fn gauges(self) -> [(&'static str, Option<f64>); 13] {
        let kib = |value: Option<u64>| value.map(|v| v as f64);
        let count = |value: Option<u64>| value.map(|v| v as f64);
        let percent = |value: Option<u32>| value.map(|v| f64::from(v) / 100.0);
        [
            ("ledger_process_rss_kb", kib(self.rss_kb)),
            ("ledger_process_pss_kb", kib(self.pss_kb)),
            ("ledger_process_uss_kb", kib(self.uss_kb)),
            ("ledger_process_page_faults_minor", count(self.minor_faults)),
            ("ledger_process_page_faults_major", count(self.major_faults)),
            (
                "ledger_psi_cpu_some_avg10_percent",
                percent(self.psi_cpu_some_avg10),
            ),
            (
                "ledger_psi_memory_some_avg10_percent",
                percent(self.psi_memory_some_avg10),
            ),
            (
                "ledger_psi_memory_full_avg10_percent",
                percent(self.psi_memory_full_avg10),
            ),
            (
                "ledger_psi_io_some_avg10_percent",
                percent(self.psi_io_some_avg10),
            ),
            (
                "ledger_psi_io_full_avg10_percent",
                percent(self.psi_io_full_avg10),
            ),
            ("ledger_cgroup_cpu_periods", count(self.cgroup_cpu_periods)),
            (
                "ledger_cgroup_cpu_throttled",
                count(self.cgroup_cpu_throttled),
            ),
            (
                "ledger_cgroup_cpu_throttled_usec",
                count(self.cgroup_cpu_throttled_usec),
            ),
        ]
    }

    /// Render the present gauges as `name=value` pairs. An absent source
    /// is an absent pair, so an unreadable procfs file can never show up
    /// as a misleading zero.
    #[must_use]
    fn log_line(self) -> String {
        self.gauges()
            .into_iter()
            .filter_map(|(name, value)| value.map(|v| format!("{name}={v}")))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The present gauges as Prometheus metric points, in log-line order.
    fn points(self) -> Vec<MetricPoint> {
        self.gauges()
            .into_iter()
            .filter_map(|(name, value)| value.map(|v| MetricPoint::gauge(name, v)))
            .collect()
    }

    /// Render the present gauges as Prometheus text exposition. An absent
    /// source contributes no sample, exactly like the log line.
    #[must_use]
    fn prometheus_line(self) -> String {
        prometheus_text(&self.points())
    }
}

/// One live sample rendered as the log line; empty when nothing is
/// readable (for example on a non-Linux host).
#[must_use]
pub fn sample_line() -> String {
    RuntimeSample::read().log_line()
}

/// One live sample rendered as Prometheus text; empty when nothing is
/// readable.
#[must_use]
pub fn prometheus_line() -> String {
    RuntimeSample::read().prometheus_line()
}

/// Emit one sample: the `runtime_metrics` log line and the
/// `runtime_metrics_prometheus` text exposition. An empty sample emits
/// nothing at all.
fn sample_once() {
    let sample = RuntimeSample::read();
    let line = sample.log_line();
    if !line.is_empty() {
        tracing::info!(target: "runtime_metrics", "{}", line);
    }
    let text = sample.prometheus_line();
    if !text.is_empty() {
        tracing::info!(target: PROMETHEUS_TARGET, "{}", text);
    }
}

/// Spawn the periodic sampler (the detached-task pattern main uses). The
/// first pass runs synchronously so the gauges are logged from boot.
#[must_use]
pub fn spawn_sampler() -> tokio::task::JoinHandle<()> {
    sample_once();
    tokio::spawn(async {
        let mut tick = tokio::time::interval(SAMPLE_INTERVAL);
        // The first tick is immediate; the synchronous pass above
        // already covered it.
        tick.tick().await;
        loop {
            tick.tick().await;
            sample_once();
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const STATUS: &str = "Name:\tledger-api\nVmHWM:\t  20480 kB\nVmRSS:\t  18432 kB\n";
    const SMAPS: &str = "Rss:               18432 kB\n\
                         Pss:               12345 kB\n\
                         Private_Clean:      1024 kB\n\
                         Private_Dirty:      4096 kB\n";
    // The comm field deliberately contains spaces and parentheses.
    const STAT: &str = "4242 (ledger api (test)) S 0 0 0 0 0 0 321 0 7 0 11 13 0 0 0";
    const PSI_CPU: &str = "some avg10=1.25 avg60=0.50 avg300=0.10 total=1234\n";
    const PSI_MEMORY: &str = "some avg10=2.50 avg60=1.00 avg300=0.25 total=99\n\
                             full avg10=1.50 avg60=0.75 avg300=0.10 total=42\n";
    const PSI_IO: &str = "some avg10=3.75 avg60=2.00 avg300=0.50 total=77\n\
                         full avg10=3.25 avg60=1.50 avg300=0.25 total=33\n";
    const CPU_STAT: &str = "usage_usec 100\nuser_usec 50\nsystem_usec 50\n\
                            nr_periods 10\nnr_throttled 2\nthrottled_usec 500\n";

    fn full_sources() -> RuntimeSources<'static> {
        RuntimeSources {
            status: Some(STATUS),
            smaps_rollup: Some(SMAPS),
            stat: Some(STAT),
            psi_cpu: Some(PSI_CPU),
            psi_memory: Some(PSI_MEMORY),
            psi_io: Some(PSI_IO),
            cgroup_cpu_stat: Some(CPU_STAT),
        }
    }

    #[test]
    fn parse_reads_every_source() {
        let sample = RuntimeSample::parse(full_sources());
        assert_eq!(sample.rss_kb, Some(18432));
        assert_eq!(sample.pss_kb, Some(12345));
        assert_eq!(sample.uss_kb, Some(5120));
        assert_eq!(sample.minor_faults, Some(321));
        assert_eq!(sample.major_faults, Some(7));
        assert_eq!(sample.psi_cpu_some_avg10, Some(125));
        assert_eq!(sample.psi_memory_some_avg10, Some(250));
        assert_eq!(sample.psi_memory_full_avg10, Some(150));
        assert_eq!(sample.psi_io_some_avg10, Some(375));
        assert_eq!(sample.psi_io_full_avg10, Some(325));
        assert_eq!(sample.cgroup_cpu_periods, Some(10));
        assert_eq!(sample.cgroup_cpu_throttled, Some(2));
        assert_eq!(sample.cgroup_cpu_throttled_usec, Some(500));
    }

    #[test]
    fn absent_and_malformed_sources_stay_none() {
        let sample = RuntimeSample::parse(RuntimeSources {
            status: Some("not a status file"),
            stat: Some("garbage"),
            psi_memory: Some("some avg10=oops avg60=0 avg300=0 total=0\n"),
            ..RuntimeSources::default()
        });
        assert_eq!(sample, RuntimeSample::default());
        assert_eq!(sample.log_line(), "");
        for (name, value) in sample.gauges() {
            assert!(
                value.is_none(),
                "{name} must not export from an absent source"
            );
        }
    }

    #[test]
    fn log_line_names_present_gauges_and_omits_absent_ones() {
        let line = RuntimeSample::parse(full_sources()).log_line();
        assert!(line.contains("ledger_process_rss_kb=18432"), "{line}");
        assert!(line.contains("ledger_process_uss_kb=5120"), "{line}");
        assert!(
            line.contains("ledger_process_page_faults_major=7"),
            "{line}"
        );
        assert!(
            line.contains("ledger_psi_cpu_some_avg10_percent=1.25"),
            "{line}"
        );
        assert!(
            line.contains("ledger_cgroup_cpu_throttled_usec=500"),
            "{line}"
        );

        // Only status is readable: the memory gauges appear, everything
        // else is omitted rather than exported as zero.
        let partial = RuntimeSample::parse(RuntimeSources {
            status: Some(STATUS),
            ..RuntimeSources::default()
        })
        .log_line();
        assert!(partial.contains("ledger_process_rss_kb=18432"), "{partial}");
        assert!(
            !partial.contains("ledger_psi_cpu_some_avg10_percent"),
            "{partial}"
        );
        assert!(!partial.contains("ledger_cgroup_cpu_periods"), "{partial}");
    }

    #[test]
    fn prometheus_text_renders_present_gauges() {
        let text = RuntimeSample::parse(full_sources()).prometheus_line();
        assert!(
            text.contains("# TYPE ledger_process_rss_kb gauge"),
            "{text}"
        );
        assert!(text.contains("ledger_process_rss_kb 18432"), "{text}");
        assert!(text.contains("ledger_process_uss_kb 5120"), "{text}");
        assert!(
            text.contains("ledger_process_page_faults_major 7"),
            "{text}"
        );
        assert!(
            text.contains("ledger_psi_cpu_some_avg10_percent 1.25"),
            "{text}"
        );
        assert!(
            text.contains("ledger_cgroup_cpu_throttled_usec 500"),
            "{text}"
        );
        assert!(text.ends_with('\n'), "{text}");

        // An absent source contributes no sample, never a zero.
        let partial = RuntimeSample::parse(RuntimeSources {
            status: Some(STATUS),
            ..RuntimeSources::default()
        })
        .prometheus_line();
        assert!(partial.contains("ledger_process_rss_kb 18432"), "{partial}");
        assert!(
            !partial.contains("ledger_psi_cpu_some_avg10_percent"),
            "{partial}"
        );
        assert_eq!(
            RuntimeSample::parse(RuntimeSources::default()).prometheus_line(),
            ""
        );
    }
}
