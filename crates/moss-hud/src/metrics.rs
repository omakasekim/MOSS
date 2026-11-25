#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemMetrics {
    pub cpu_percent: Option<u8>,
    pub memory_percent: Option<u8>,
}

impl SystemMetrics {
    pub fn unknown() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTimes {
    total: u64,
    idle: u64,
}

#[derive(Debug, Default)]
pub struct CpuSampler {
    previous: Option<CpuTimes>,
}

impl CpuSampler {
    pub fn sample(&mut self, proc_stat: &str) -> Option<u8> {
        let current = parse_cpu_times(proc_stat)?;
        let result = self.previous.and_then(|previous| {
            let total = current.total.checked_sub(previous.total)?;
            let idle = current.idle.checked_sub(previous.idle)?;
            (total > 0).then(|| (((total - idle) as u128 * 100) / total as u128).min(100) as u8)
        });
        self.previous = Some(current);
        result
    }
}

fn parse_cpu_times(proc_stat: &str) -> Option<CpuTimes> {
    let cpu_line = proc_stat.lines().find(|line| line.starts_with("cpu "))?;
    let values = cpu_line
        .split_whitespace()
        .skip(1)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if values.len() < 4 {
        return None;
    }
    let total = values
        .iter()
        .take(8)
        .try_fold(0_u64, |sum, value| sum.checked_add(*value))?;
    let idle = values[3].checked_add(values.get(4).copied().unwrap_or(0))?;
    Some(CpuTimes { total, idle })
}

pub fn parse_memory_percent(proc_meminfo: &str) -> Option<u8> {
    let mut total_kib = None;
    let mut available_kib = None;
    for line in proc_meminfo.lines() {
        let (key, rest) = line.split_once(':')?;
        let value = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        match key {
            "MemTotal" => total_kib = Some(value),
            "MemAvailable" => available_kib = Some(value),
            _ => {}
        }
    }
    let total = total_kib?;
    let available = available_kib?;
    if total == 0 || available > total {
        return None;
    }
    Some((((total - available) as u128 * 100) / total as u128).min(100) as u8)
}

#[cfg(target_os = "linux")]
pub fn read_system_metrics(cpu: &mut CpuSampler) -> SystemMetrics {
    let cpu_percent = std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|contents| cpu.sample(&contents));
    let memory_percent = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| parse_memory_percent(&contents));
    SystemMetrics {
        cpu_percent,
        memory_percent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CPU_FIRST: &str = "cpu  100 0 50 800 50 0 0 0 10 2\ncpu0 1 0 1 8 0 0 0 0\n";
    const CPU_SECOND: &str = "cpu  120 0 60 900 70 0 0 0 60 12\ncpu0 1 0 1 8 0 0 0 0\n";

    #[test]
    fn cpu_sampler_calculates_busy_fraction_from_proc_stat_fixture() {
        let mut sampler = CpuSampler::default();
        assert_eq!(sampler.sample(CPU_FIRST), None);
        assert_eq!(sampler.sample(CPU_SECOND), Some(20));
    }

    #[test]
    fn memory_parser_uses_available_memory_and_rejects_invalid_fixtures() {
        assert_eq!(
            parse_memory_percent("MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 400 kB\n"),
            Some(60)
        );
        assert_eq!(
            parse_memory_percent("MemTotal: 0 kB\nMemAvailable: 0 kB\n"),
            None
        );
        assert_eq!(parse_memory_percent("MemTotal: unknown\n"), None);
    }
}
