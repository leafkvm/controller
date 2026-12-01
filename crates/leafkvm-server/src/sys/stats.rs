// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! System statistics properties (system.proto): static facts about the
//! device, live CPU/memory metrics, and the device clock.
//!
//! `system_static_info` rides the on-connect burst. `system_metrics` and
//! `system_time` are lazy properties: the values drift continuously, so
//! there is no change to watch and no server-side cadence — a client
//! showing live stats polls request_property at the rate its view needs,
//! and every poll samples the sources fresh.

use std::sync::{LazyLock, Mutex};

use leafkvm_common::proto::{self, property::Prop};
use sysinfo::{Networks, System};

use super::iio::Channel;
use crate::properties::{PropertySource, Registry};

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(StaticInfo));
    registry.register(Box::new(Metrics));
    registry.register(Box::new(Time));
}

/// One shared sysinfo handle: CPU usage is the delta between two
/// refreshes, so successive metric polls must hit the same instance.
/// (The first poll after startup reports 0% for lack of a baseline.)
static SYSTEM: LazyLock<Mutex<System>> = LazyLock::new(|| Mutex::new(System::new()));

// The board's ADC channels (named in the device tree); absent on a PC
// test build, where they read 0.
static SUPPLY_VOLTAGE: LazyLock<Option<Channel>> =
    LazyLock::new(|| Channel::voltage("voltage-divider-supply", 0).ok());
static HDMI_5V: LazyLock<Option<Channel>> = LazyLock::new(|| Channel::voltage("hd_5v", 0).ok());
static USB1_CURRENT: LazyLock<Option<Channel>> =
    LazyLock::new(|| Channel::current("iin_usb1", 0).ok());
static USB2_CURRENT: LazyLock<Option<Channel>> =
    LazyLock::new(|| Channel::current("iin_usb2", 0).ok());

fn sample(channel: &LazyLock<Option<Channel>>) -> u32 {
    channel
        .as_ref()
        .and_then(|ch| ch.read().ok())
        .map_or(0, |v| v.max(0.0).round() as u32)
}

// Include the kernel's own allocations, which MemTotal excludes. This is
// kernel-registered RAM, not installed DDR capacity including secure memory.
static MAPPED_MEMORY: LazyLock<Option<u64>> =
    LazyLock::new(|| memory_from_iomem(&std::fs::read_to_string("/proc/iomem").ok()?));

fn memory_from_iomem(iomem: &str) -> Option<u64> {
    let mut total = 0u64;
    for line in iomem
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
    {
        let Some((range, name)) = line.split_once(':') else { continue };
        if name.trim() != "System RAM" {
            continue;
        }
        let (start, end) = range.trim().split_once('-')?;
        let start = u64::from_str_radix(start, 16).ok()?;
        let end = u64::from_str_radix(end, 16).ok()?;
        if start == 0 && end == 0 {
            return None; // Addresses hidden by the kernel's access restrictions.
        }
        total = total.checked_add(end.checked_sub(start)?.checked_add(1)?)?;
    }
    (total > 0).then_some(total)
}

struct StaticInfo;

impl PropertySource for StaticInfo {
    fn number(&self) -> u32 {
        Prop::SystemStaticInfo(Default::default()).number()
    }

    fn current(&self) -> Option<Prop> {
        let mut sys = SYSTEM.lock().unwrap();
        sys.refresh_cpu_all();
        sys.refresh_memory();

        let mut eth_mac = String::new();
        let mut wlan_mac = String::new();
        for (name, data) in &Networks::new_with_refreshed_list() {
            let mac = || data.mac_address().to_string().to_uppercase();
            if name.as_str() == crate::net::generate::ethernet_ifname() {
                eth_mac = mac();
            } else if name.as_str() == crate::net::generate::wlan_ifname() {
                wlan_mac = mac();
            }
        }

        Some(Prop::SystemStaticInfo(proto::SystemStaticInfo {
            os_name: System::long_os_version().unwrap_or_default(),
            kernel_version: System::kernel_version().unwrap_or_default(),
            hostname: System::host_name().unwrap_or_default(),
            eth_mac,
            wlan_mac,
            cpu_model_name: sys
                .cpus()
                .first()
                .map(|c| c.brand().to_string())
                .unwrap_or_default(),
            cpu_cores_logical: sys.cpus().len() as u32,
            mem_total_bytes: MAPPED_MEMORY
                .filter(|&bytes| bytes >= sys.total_memory())
                .unwrap_or_else(|| sys.total_memory()),
            swap_total_bytes: sys.total_swap(),
        }))
    }
}

struct Metrics;

impl PropertySource for Metrics {
    fn number(&self) -> u32 {
        Prop::SystemMetrics(Default::default()).number()
    }

    fn lazy(&self) -> bool {
        true
    }

    fn current(&self) -> Option<Prop> {
        let mut sys = SYSTEM.lock().unwrap();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let load = System::load_average();

        Some(Prop::SystemMetrics(proto::SystemMetrics {
            cpu_usage_percent: sys.global_cpu_usage(),
            cpu_load_avg: load.one as f32,
            cpu_load_avg_5m: load.five as f32,
            cpu_load_avg_15m: load.fifteen as f32,
            cpu_temperature_celsius: read_scaled("/sys/class/thermal/thermal_zone0/temp", 1000.0),
            cpu_frequency_mhz: read_scaled(
                "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq",
                1000.0,
            ),
            mem_used_bytes: sys.used_memory(),
            mem_free_bytes: sys.free_memory(),
            mem_available_bytes: sys.available_memory(),
            mem_total_bytes: sys.total_memory(),
            supply_voltage_mv: sample(&SUPPLY_VOLTAGE),
            hdmi_5v_mv: sample(&HDMI_5V),
            usb1_current_ma: sample(&USB1_CURRENT),
            usb2_current_ma: sample(&USB2_CURRENT),
            ddr: super::ddr::sample(),
        }))
    }
}

/// A single sysfs number divided by `divisor`; 0.0 when absent (a PC test
/// build has no thermal_zone0 or cpufreq policy).
fn read_scaled(path: &str, divisor: f32) -> f32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .map(|v| v / divisor)
        .unwrap_or_default()
}

struct Time;

impl PropertySource for Time {
    fn number(&self) -> u32 {
        Prop::SystemTime(Default::default()).number()
    }

    fn lazy(&self) -> bool {
        true
    }

    fn current(&self) -> Option<Prop> {
        Some(Prop::SystemTime(proto::SystemTime {
            // Not chrono::Local: see sys::tz for why that would lag.
            local_time: chrono::Utc::now()
                .with_timezone(&super::tz::current())
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            uptime_secs: System::uptime(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_inclusive_endpoints_and_only_top_level_ram() {
        let iomem = concat!(
            "00000000-00000fff : System RAM\n",
            "  00000000-000007ff : System RAM\n",
            "00001000-00001fff : reserved\n",
            "100000000-100000fff : System RAM\n",
        );
        assert_eq!(memory_from_iomem(iomem), Some(8192));
    }
}
