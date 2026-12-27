use super::*;
use libproc::{
    libproc::{
        bsd_info::BSDInfo,
        pid_rusage::{RUsageInfoV4, pidrusage},
        proc_pid::pidinfo,
    },
    processes::{ProcFilter, pids_by_type},
};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static HZ: LazyLock<f64> = LazyLock::new(|| output("sysctl", &["-n", "hw.tbfrequency"]).parse().unwrap());

#[derive(Default)]
pub struct Sample {
    pub cpu: f64,
    pub mib: f64,
    pub procs: usize,
}

pub fn snapshot(roots: &[u32], retained: &mut HashMap<u32, f64>) -> Sample {
    visit_tree(roots, retained, |_, _| {})
}

pub fn visit_tree(roots: &[u32], retained: &mut HashMap<u32, f64>, mut visit: impl FnMut(i32, u64)) -> Sample {
    let mut children = HashMap::<_, Vec<_>>::new();
    for pid in pids_by_type(ProcFilter::All).unwrap() {
        if let Ok(info) = pidinfo::<BSDInfo>(pid as i32, 0) {
            children.entry(info.pbi_ppid).or_default().push(pid);
        }
    }
    let mut seen = HashSet::new();
    let mut bytes = 0;
    for &root in roots {
        let mut ticks = 0;
        let mut todo = vec![root];
        while let Some(pid) = todo.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(kids) = children.remove(&pid) {
                todo.extend(kids)
            }
            if let Ok(r) = pidrusage::<RUsageInfoV4>(pid as i32) {
                visit(pid as i32, r.ri_phys_footprint);
                bytes += r.ri_phys_footprint;
                ticks += r.ri_user_time + r.ri_system_time + r.ri_child_user_time + r.ri_child_system_time;
            } else {
                seen.remove(&pid);
            }
        }
        let cpu = retained.entry(root).or_default();
        *cpu = cpu.max(ticks as f64 / *HZ);
    }
    Sample { cpu: retained.values().sum(), mib: bytes as f64 / 1048576., procs: seen.len() }
}

pub fn summary(rows: &[Sample], baseline: f64) -> Value {
    json!({"peak_mib":rows.iter().map(|r|r.mib).fold(0.,f64::max),
        "mean_mib":rows.iter().map(|r|r.mib).sum::<f64>()/rows.len() as f64,
        "peak_procs":rows.iter().map(|r|r.procs).max(),
        "cpu_s":rows.iter().map(|r|r.cpu).fold(0.,f64::max)-baseline,"samples":rows.len()})
}

pub fn measure<T>(roots: &[u32], period: u64, work: impl FnOnce() -> T) -> (T, Value, Vec<Sample>) {
    let read = || snapshot(roots, &mut HashMap::new());
    let first = read();
    thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let worker = scope.spawn(move || {
            let mut rows = vec![read()];
            while rx.recv_timeout(ms(period)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                rows.push(read())
            }
            rows.push(read());
            rows
        });
        let result = work();
        drop(tx);
        let rows = worker.join().unwrap();
        (result, summary(&rows, first.cpu), rows)
    })
}
