// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! DDR bandwidth metrics from `/dev/leafkvm-ddrmon`.
use leafkvm_common::proto;

pub(super) fn sample() -> Option<proto::DdrMetrics> {
    let text = std::fs::read_to_string("/dev/leafkvm-ddrmon").ok()?;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return None;
    }
    let now = (time.tv_sec as u64)
        .checked_mul(1_000_000_000)?
        .checked_add(time.tv_nsec as u64)?;
    parse(&text, now)
}

fn parse(text: &str, now: u64) -> Option<proto::DdrMetrics> {
    let fields: Vec<u64> = text
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [version, read, write, elapsed, frequency, width, at]: [u64; 7] = fields.try_into().ok()?;
    if version != 1
        || elapsed == 0
        || elapsed > 3_000_000_000
        || now.checked_sub(at)? > 3_000_000_000
        || !(1..=1_200_000_000).contains(&frequency)
        || ![8, 16, 32].contains(&width)
    {
        return None;
    }
    let rate = |bytes: u64| -> Option<u64> {
        (u128::from(bytes) * 1_000_000_000 / u128::from(elapsed))
            .try_into()
            .ok()
    };
    let read = rate(read)?;
    let write = rate(write)?;
    let total = read.checked_add(write)?;
    let peak = frequency.checked_mul(2)?.checked_mul(width / 8)?;
    Some(proto::DdrMetrics {
        read_bytes_per_second: read,
        write_bytes_per_second: write,
        peak_bytes_per_second: peak,
        bandwidth_usage_percent: (total as f64 / peak as f64 * 100.0) as f32,
        frequency_hz: frequency,
        bus_width_bits: width as u32,
        sample_duration_ms: (elapsed / 1_000_000) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_real_window_and_ddr_data_rate_without_vendor_double_count() {
        let m = parse(
            "1 800000000 400000000 500000000 798000000 32 1000000000\n",
            1_100_000_000,
        )
        .unwrap();
        assert_eq!(m.read_bytes_per_second, 1_600_000_000);
        assert_eq!(m.write_bytes_per_second, 800_000_000);
        assert_eq!(m.peak_bytes_per_second, 6_384_000_000);
        assert!((m.bandwidth_usage_percent - 37.594).abs() < 0.001);
        assert_eq!(m.sample_duration_ms, 500);
        let faster = parse(
            "1 800000000 400000000 500000000 1053000000 32 1000000000",
            1_100_000_000,
        )
        .unwrap();
        assert_eq!(faster.peak_bytes_per_second, 8_424_000_000);
    }
}
