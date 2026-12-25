// SPDX-License-Identifier: GPL-3.0-or-later
//! TCP ports processes listen on, so a forgotten dev server reads as "vite :5173" and is easy
//! to recognise. Windows reads the owner of every listening socket from the IP Helper table;
//! elsewhere this returns nothing for now.

use std::collections::HashMap;

#[cfg(windows)]
pub fn listening() -> HashMap<u32, Vec<u16>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    let mut out: HashMap<u32, Vec<u16>> = HashMap::new();
    for af in [AF_INET, AF_INET6] {
        // u32 words keep the table aligned for its rows
        let mut buf: Vec<u32> = Vec::new();
        let mut size = 0u32;
        let mut ok = false;
        for _ in 0..4 {
            let r = unsafe { GetExtendedTcpTable(buf.as_mut_ptr().cast(), &mut size, 0, af, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if r == 0 {
                ok = true;
                break;
            }
            if r != ERROR_INSUFFICIENT_BUFFER {
                break;
            }
            buf = vec![0u32; size as usize / 4 + 1];
        }
        if !ok || buf.is_empty() {
            continue;
        }
        let n = buf[0] as usize;
        // the port sits in the low 16 bits, in network byte order
        let port = |raw: u32| u16::from_be((raw & 0xFFFF) as u16);
        unsafe {
            let rows = buf.as_ptr().add(1).cast::<u8>();
            for i in 0..n {
                let (pid, p) = if af == AF_INET {
                    let row = &*rows.cast::<MIB_TCPROW_OWNER_PID>().add(i);
                    (row.dwOwningPid, port(row.dwLocalPort))
                } else {
                    let row = &*rows.cast::<MIB_TCP6ROW_OWNER_PID>().add(i);
                    (row.dwOwningPid, port(row.dwLocalPort))
                };
                let v = out.entry(pid).or_default();
                if !v.contains(&p) {
                    v.push(p);
                }
            }
        }
    }
    for v in out.values_mut() {
        v.sort_unstable();
    }
    out
}

#[cfg(not(windows))]
pub fn listening() -> HashMap<u32, Vec<u16>> {
    HashMap::new()
}

/// " :5173 :3000" for the first ports of these processes; empty when none listen.
pub fn label(map: &HashMap<u32, Vec<u16>>, pids: impl IntoIterator<Item = u32>) -> String {
    let mut all: Vec<u16> = pids.into_iter().filter_map(|p| map.get(&p)).flatten().copied().collect();
    all.sort_unstable();
    all.dedup();
    let more = all.len().saturating_sub(3);
    let mut s: String = all.iter().take(3).map(|p| format!(" :{p}")).collect();
    if more > 0 {
        s.push_str(&format!(" +{more}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_lists_a_few_ports_once() {
        let m: HashMap<u32, Vec<u16>> = [(1, vec![5173, 24678]), (2, vec![5173]), (3, vec![1, 2, 3])].into_iter().collect();
        assert_eq!(label(&m, [1, 2]), " :5173 :24678");
        assert_eq!(label(&m, [1, 3]), " :1 :2 :3 +2");
        assert_eq!(label(&m, [9]), "");
    }

    #[cfg(windows)]
    #[test]
    fn sees_a_port_this_process_listens_on() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        let m = listening();
        assert!(m.get(&std::process::id()).map(|v| v.contains(&p)).unwrap_or(false), "port {p} of this process: {:?}", m.get(&std::process::id()));
    }
}
