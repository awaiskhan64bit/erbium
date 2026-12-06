//! Working-set measurement for the shell (`--mem`).
//!
//! The shell's own heap is small; most of erbium's RAM lives in the WebView2
//! process tree. `--mem` prints both every few seconds, so memory work is
//! measured instead of guessed. Thin Windows syscalls below, pure aggregation
//! above them.
//!
//! Working set overcounts pages shared between processes; the tree total is
//! an upper bound, useful for before/after comparisons of the same build.

use std::process;

/// Seconds between `--mem` reports.
pub const REPORT_INTERVAL_SECS: u64 = 5;

/// Pids in the process tree rooted at `root`, from `(pid, parent)` pairs.
/// Guards against cycles and duplicate pids in a live snapshot.
pub fn tree_pids(root: u32, processes: &[(u32, u32)]) -> Vec<u32> {
    let mut tree = vec![root];
    let mut next = 0;
    while next < tree.len() {
        let parent = tree[next];
        next += 1;
        for &(pid, ppid) in processes {
            if ppid == parent && !tree.contains(&pid) {
                tree.push(pid);
            }
        }
    }
    tree
}

/// Bytes as mebibytes, the unit the report uses.
pub fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// One report line. `tree` is (measured processes, total working set bytes).
pub fn format_report(shell_ws: usize, tree: Option<(usize, usize)>) -> String {
    match tree {
        Some((processes, ws)) => format!(
            "mem: shell {:.1} MB, tree ({processes} processes) {:.1} MB",
            mb(shell_ws),
            mb(ws)
        ),
        None => format!("mem: shell {:.1} MB", mb(shell_ws)),
    }
}

/// Print one report: the shell process and, when the snapshot works, its tree.
pub fn report() {
    let root = process::id();
    let shell_ws = sys::working_set(root).unwrap_or(0);
    let processes = sys::processes();
    let tree = if processes.is_empty() {
        None
    } else {
        let mut measured = 0;
        let mut total = 0;
        for pid in tree_pids(root, &processes) {
            if let Some(ws) = sys::working_set(pid) {
                measured += 1;
                total += ws;
            }
        }
        Some((measured, total))
    };
    println!("{}", format_report(shell_ws, tree));
}

#[cfg(windows)]
mod sys {
    //! Only what the report needs: a process list and each process's working
    //! set. Declared directly like webview2.rs does, no new dependency.

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    /// PROCESSENTRY32W, exactly as the Win32 header lays it out on x64.
    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_VM_READ: u32 = 0x0010;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> isize;
        fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    /// Every live process as (pid, parent pid).
    pub fn processes() -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        // SAFETY: the snapshot handle is checked and closed; `entry` is a POD
        // struct whose dw_size is set to its own size before the call.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    out.push((entry.th32_process_id, entry.th32_parent_process_id));
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
        out
    }

    /// Working set of one process, if it can be opened and queried.
    pub fn working_set(pid: u32) -> Option<usize> {
        // Least privilege first; the documented query+read pair as a fallback
        // for processes that reject limited-information handles.
        for access in [
            PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
        ] {
            // SAFETY: the handle is checked, used only for a query, and closed
            // exactly once before returning.
            unsafe {
                let handle = OpenProcess(access, 0, pid);
                if handle == 0 {
                    continue;
                }
                let mut counters = ProcessMemoryCounters::default();
                counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
                let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
                CloseHandle(handle);
                if ok != 0 {
                    return Some(counters.working_set_size);
                }
            }
        }
        None
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn processes() -> Vec<(u32, u32)> {
        Vec::new()
    }

    pub fn working_set(_pid: u32) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_follows_children_and_grandchildren() {
        let processes = [(2, 1), (3, 2), (4, 1), (5, 99)];
        let mut tree = tree_pids(1, &processes);
        tree.sort_unstable();
        assert_eq!(tree, [1, 2, 3, 4]);
    }

    #[test]
    fn tree_survives_cycles_and_duplicates() {
        let processes = [(1, 5), (5, 1), (5, 1), (3, 3)];
        let mut tree = tree_pids(1, &processes);
        tree.sort_unstable();
        assert_eq!(tree, [1, 5]);
    }

    #[test]
    fn lone_root_has_no_children() {
        assert_eq!(tree_pids(7, &[]), [7]);
    }

    #[test]
    fn mb_converts_binary_megabytes() {
        assert_eq!(mb(0), 0.0);
        assert_eq!(mb(1024 * 1024), 1.0);
        assert_eq!(mb(1536 * 1024), 1.5);
    }

    #[test]
    fn report_shows_the_shell_and_the_tree() {
        assert_eq!(
            format_report(2 * 1024 * 1024, Some((4, 100 * 1024 * 1024))),
            "mem: shell 2.0 MB, tree (4 processes) 100.0 MB"
        );
        assert_eq!(format_report(1024 * 1024, None), "mem: shell 1.0 MB");
    }
}
