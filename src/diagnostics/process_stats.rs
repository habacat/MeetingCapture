use crate::config::types::{MeetingCaptureError, Result};
use std::time::{Duration, Instant};

const MIN_CPU_SAMPLE_WINDOW: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProcessResourceSnapshot {
    pub cpu_percent: f64,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
}

#[derive(Debug)]
pub struct ProcessResourceSampler {
    last_proc_time_100ns: Option<u64>,
    last_wall_instant: Option<Instant>,
    last_cpu_percent: f64,
    logical_cpus: f64,
}

impl Default for ProcessResourceSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessResourceSampler {
    pub fn new() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0)
            .max(1.0);
        Self {
            last_proc_time_100ns: None,
            last_wall_instant: None,
            last_cpu_percent: 0.0,
            logical_cpus: cpus,
        }
    }

    pub fn sample(&mut self) -> Result<ProcessResourceSnapshot> {
        #[cfg(windows)]
        {
            self.sample_win32()
        }
        #[cfg(not(windows))]
        {
            Ok(ProcessResourceSnapshot::default())
        }
    }

    #[cfg(windows)]
    fn sample_win32(&mut self) -> Result<ProcessResourceSnapshot> {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();

        let mut mem_counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };

        // SAFETY: Querying current process handle returned by GetCurrentProcess() with valid stack-allocated structs.
        unsafe {
            let handle = GetCurrentProcess();
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
                .map_err(|e| MeetingCaptureError::Win32(format!("GetProcessTimes failed: {e}")))?;

            GetProcessMemoryInfo(
                handle,
                &mut mem_counters as *mut PROCESS_MEMORY_COUNTERS_EX
                    as *mut PROCESS_MEMORY_COUNTERS,
                mem_counters.cb,
            )
            .map_err(|e| MeetingCaptureError::Win32(format!("GetProcessMemoryInfo failed: {e}")))?;
        }

        let proc_time_100ns = filetime_to_u64(kernel).saturating_add(filetime_to_u64(user));
        let now = Instant::now();

        let cpu_percent = match (self.last_proc_time_100ns, self.last_wall_instant) {
            (Some(prev_proc), Some(prev_wall)) => {
                let elapsed = now.duration_since(prev_wall);
                if elapsed >= MIN_CPU_SAMPLE_WINDOW {
                    let elapsed_secs = elapsed.as_secs_f64();
                    let delta_100ns = proc_time_100ns.saturating_sub(prev_proc) as f64;
                    let total_capacity_100ns = elapsed_secs * 10_000_000.0 * self.logical_cpus;
                    let computed = ((delta_100ns / total_capacity_100ns) * 100.0).clamp(0.0, 100.0);
                    self.last_proc_time_100ns = Some(proc_time_100ns);
                    self.last_wall_instant = Some(now);
                    self.last_cpu_percent = computed;
                    computed
                } else {
                    // Within 200ms quantum window: preserve baseline so 15.6ms OS clock ticks
                    // don't alias into 0%/100% sawtooth spikes or get discarded on rapid calls.
                    self.last_cpu_percent
                }
            }
            _ => {
                self.last_proc_time_100ns = Some(proc_time_100ns);
                self.last_wall_instant = Some(now);
                self.last_cpu_percent = 0.0;
                0.0
            }
        };

        Ok(ProcessResourceSnapshot {
            cpu_percent,
            working_set_bytes: mem_counters.WorkingSetSize as u64,
            private_bytes: mem_counters.PrivateUsage as u64,
        })
    }
}

#[cfg(windows)]
#[inline]
fn filetime_to_u64(ft: windows::Win32::Foundation::FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_resource_sampler_reports_non_zero_memory() {
        let mut sampler = ProcessResourceSampler::new();
        let first = sampler.sample().unwrap();
        assert!(first.working_set_bytes > 0);
        assert!(first.private_bytes > 0);
        assert!(first.cpu_percent >= 0.0);

        std::thread::sleep(std::time::Duration::from_millis(10));
        let second = sampler.sample().unwrap();
        assert!(second.working_set_bytes > 0);
        assert!(second.private_bytes > 0);
        assert!((0.0..=100.0).contains(&second.cpu_percent));
    }
}
