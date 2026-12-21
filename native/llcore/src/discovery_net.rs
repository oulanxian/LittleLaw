//! discovery 的真实网络层:网卡枚举(含子网掩码)、发现
//! socket 绑定/组播加入、逐网卡广播宣告计划。
//!
//! 背景(Windows 发现不了 iOS 的内核侧根因):
//! - 旧实现只在 unix 用 getifaddrs 枚举网卡,Windows 只靠
//!   UDP connect 探测默认路由源地址一条。多网卡(有线+
//!   Wi-Fi/VPN/虚拟网卡)时默认路由常不在 iOS 所在网段,
//!   广播地址与子网扫描范围随之算错网段,iOS 收不到
//!   Windows 的宣告/扫描;且掩码恒为空,广播只能按 /24
//!   猜。现 Windows 用 GetIpAddrTable 枚举全部 IPv4+掩码,
//!   unix getifaddrs 同步读 ifa_netmask。
//! - 旧实现宣告只用一个绑定 0.0.0.0 的 socket 发组播+
//!   广播:Windows 上受限广播 255.255.255.255 只从一张
//!   网卡发出,组播也只走默认网卡(IP_MULTICAST_IF 未设),
//!   源 IP 还可能是虚拟网卡地址,iOS 即使收到也回连不上。
//!   现逐网卡绑定源 IP 发送(定向广播+受限广播+组播,
//!   组播显式设 IP_MULTICAST_IF),回执回到对应网卡的
//!   发送 socket。
//! - 组播加入旧实现只 join UNSPECIFIED(默认网卡),现逐
//!   网卡加入,无网卡信息时才回退 UNSPECIFIED。
//! - Windows UDP 特有坑:向已关闭端口发送(子网扫描大批
//!   目标无监听)会收到 ICMP Port Unreachable,之后同一
//!   socket 的 recv_from 报 WSAECONNRESET(10054)。旧实现
//!   把它当 socket 失聪丢弃重绑,扫描一轮就毒化监听/
//!   发送 socket,回执与 iOS 单播扫描包在重绑窗口丢失。
//!   现对全部发现 socket 用 WSAIoctl 关 SIO_UDP_CONNRESET,
//!   且接收侧把 ConnectionReset 视为瞬时错误不丢 socket
//!   (双保险)。
//!
//! 接收绑定保持 0.0.0.0:discovery_port:单播/广播/组播
//! 都能收,是正确口径;不设 SO_REUSEADDR(Windows 上语义
//! 是允许抢占绑定,不安全),端口被占时由发现线程退避
//! 重试,宣告/扫描仍可经发送 socket 互发现。

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};

use crate::discovery;

/// 一张网卡的 IPv4 地址与子网掩码(掩码未知时 None,
/// 广播/扫描按 discovery 的 /24、/22 等回退口径)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Interface {
    pub addr: Ipv4Addr,
    pub mask: Option<Ipv4Addr>,
}

fn usable_ipv4(ip: &Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_broadcast()
}

fn push_interface(out: &mut Vec<Ipv4Interface>, addr: Ipv4Addr, mask: Option<Ipv4Addr>) {
    if !usable_ipv4(&addr) {
        return;
    }
    match out.iter_mut().find(|i| i.addr == addr) {
        // 已有条目缺掩码时补上,不重复添加。
        Some(existing) => {
            if existing.mask.is_none() {
                existing.mask = mask;
            }
        }
        None => out.push(Ipv4Interface { addr, mask }),
    }
}

/// 枚举本机全部非回环 IPv4 接口(含掩码)。
/// unix:getifaddrs;Windows:GetIpAddrTable。枚举为空时
/// 回退默认路由探测 + HOSTNAME 解析(best-effort)。
pub fn local_ipv4_interfaces() -> Vec<Ipv4Interface> {
    let mut out: Vec<Ipv4Interface> = Vec::new();
    #[cfg(unix)]
    for iface in unix_interface_ipv4() {
        push_interface(&mut out, iface.addr, iface.mask);
    }
    #[cfg(windows)]
    for iface in windows_interface_ipv4() {
        push_interface(&mut out, iface.addr, iface.mask);
    }
    // 默认路由源地址:connect 到公网地址不发包,只查路由表。
    // 枚举漏掉它时补入(无掩码),保证至少默认网段可发现。
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                if let IpAddr::V4(v4) = addr.ip() {
                    push_interface(&mut out, v4, None);
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(hostname) = std::env::var("HOSTNAME") {
            if let Ok(addrs) = (hostname.as_str(), 0).to_socket_addrs() {
                for addr in addrs {
                    if let IpAddr::V4(v4) = addr.ip() {
                        push_interface(&mut out, v4, None);
                    }
                }
            }
        }
    }
    out
}

/// 本机非回环 IPv4 地址字符串列表(设备页/二维码候选)。
pub fn local_ipv4_addresses() -> Vec<String> {
    local_ipv4_interfaces()
        .iter()
        .map(|i| i.addr.to_string())
        .collect()
}

fn addr_mask_maps(interfaces: &[Ipv4Interface]) -> (Vec<String>, HashMap<String, String>) {
    let addresses: Vec<String> = interfaces.iter().map(|i| i.addr.to_string()).collect();
    let masks: HashMap<String, String> = interfaces
        .iter()
        .filter_map(|i| i.mask.map(|m| (i.addr.to_string(), m.to_string())))
        .collect();
    (addresses, masks)
}

/// 子网扫描范围(带真实掩码;口径见 discovery::local_scan_ranges)。
pub fn scan_ranges(
    interfaces: &[Ipv4Interface],
    unicast_only: bool,
    include_loopback_scan: bool,
) -> Vec<(u32, u32)> {
    let (addresses, masks) = addr_mask_maps(interfaces);
    let refs: Vec<&str> = addresses.iter().map(|s| s.as_str()).collect();
    discovery::local_scan_ranges(&refs, &masks, unicast_only, include_loopback_scan)
}

// ------------------------------------------------------------ 宣告计划

/// 一次宣告发送:从 bind 网卡源 IP(或 None=0.0.0.0)发往 target。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnounceSend {
    pub bind: Option<Ipv4Addr>,
    pub target: SocketAddr,
}

/// 逐网卡宣告计划:每张网卡各发定向广播(按真实掩码,
/// 无掩码按 /24)、受限广播、组播组。绑定源 IP 发送是
/// 关键:Windows 受限广播/组播只从绑定(或默认)网卡出,
/// 且 iOS 以报文源 IP 为回连地址,必须是该网段的真实 IP。
/// 无网卡信息时回退单 socket 受限广播+组播(旧行为)。
pub fn announce_plan(interfaces: &[Ipv4Interface], discovery_port: u16) -> Vec<AnnounceSend> {
    let group: Ipv4Addr = discovery::DEFAULT_MULTICAST_GROUP
        .parse()
        .unwrap_or(Ipv4Addr::new(239, 255, 42, 99));
    let mut plan: Vec<AnnounceSend> = Vec::new();
    let mut push = |bind: Option<Ipv4Addr>, ip: Ipv4Addr| {
        let send = AnnounceSend {
            bind,
            target: SocketAddr::from((ip, discovery_port)),
        };
        if !plan.contains(&send) {
            plan.push(send);
        }
    };
    if interfaces.is_empty() {
        push(None, Ipv4Addr::BROADCAST);
        push(None, group);
        return plan;
    }
    for iface in interfaces {
        let directed = match iface.mask {
            Some(mask) if discovery::mask_to_prefix(&mask.to_string()) >= 8 => {
                Ipv4Addr::from(u32::from(iface.addr) | !u32::from(mask))
            }
            _ => {
                let o = iface.addr.octets();
                Ipv4Addr::new(o[0], o[1], o[2], 255)
            }
        };
        push(Some(iface.addr), directed);
        push(Some(iface.addr), Ipv4Addr::BROADCAST);
        push(Some(iface.addr), group);
    }
    plan
}

// ------------------------------------------------------------ socket

/// 关 Windows SIO_UDP_CONNRESET:扫描向关闭端口发送后
/// 的 ICMP 不可达不再毒化后续 recv_from(WSAECONNRESET)。
/// 非 Windows 无此问题,空操作。
pub fn disable_udp_connreset(socket: &UdpSocket) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        // SIO_UDP_CONNRESET = _WSAIOW(IOC_VENDOR, 12)。
        const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
        #[link(name = "ws2_32")]
        extern "system" {
            fn WSAIoctl(
                s: usize,
                dw_io_control_code: u32,
                lpv_in_buffer: *const u8,
                cb_in_buffer: u32,
                lpv_out_buffer: *mut u8,
                cb_out_buffer: u32,
                lpcb_bytes_returned: *mut u32,
                lp_overlapped: *mut u8,
                lp_completion_routine: *mut u8,
            ) -> i32;
        }
        let enable: u32 = 0; // FALSE = 不上报连接重置
        let mut returned: u32 = 0;
        unsafe {
            let _ = WSAIoctl(
                socket.as_raw_socket() as usize,
                SIO_UDP_CONNRESET,
                &enable as *const u32 as *const u8,
                std::mem::size_of::<u32>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
    }
    #[cfg(not(windows))]
    let _ = socket;
}

/// 接收瞬时错误:超时/ would-block / Windows 连接重置
/// 都不应丢弃 socket 重绑。
pub fn is_transient_recv_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset
    ) || e.raw_os_error() == Some(10054) // WSAECONNRESET
}

/// 绑定发现监听 socket:0.0.0.0:port 收单播/广播,
/// 逐网卡加入组播组(失败不致命,广播+扫描兜底)。
pub fn bind_discovery_socket(
    port: u16,
    unicast_only: bool,
    interfaces: &[Ipv4Interface],
) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    socket.set_broadcast(true)?;
    disable_udp_connreset(&socket);
    if !unicast_only {
        if let Ok(group) = discovery::DEFAULT_MULTICAST_GROUP.parse::<Ipv4Addr>() {
            let _ = socket.set_multicast_loop_v4(true);
            let mut joined = false;
            for iface in interfaces {
                if socket.join_multicast_v4(&group, &iface.addr).is_ok() {
                    joined = true;
                }
            }
            if !joined {
                let _ = socket.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED);
            }
        }
    }
    Ok(socket)
}

/// 建发送 socket:bind=Some(网卡 IP) 时源 IP 固定为该
/// 网卡,组播出接口显式设为该网卡;None 为 0.0.0.0
/// (单播扫描/回执/extraTargets 用,路由选源)。
pub fn make_send_socket(bind: Option<Ipv4Addr>) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((bind.unwrap_or(Ipv4Addr::UNSPECIFIED), 0))?;
    socket.set_broadcast(true)?;
    disable_udp_connreset(&socket);
    if let Some(ip) = bind {
        set_multicast_if_v4(&socket, ip);
        let _ = socket.set_multicast_loop_v4(true);
    }
    Ok(socket)
}

/// 设组播出接口 IP_MULTICAST_IF(std 无此 API,手写
/// setsockopt):绑定源 IP 本已使组播从该网卡出,这里
/// 显式再设一遍,防 Windows 多网卡时组播走默认网卡。
/// 失败不致命(广播+扫描兜底)。
fn set_multicast_if_v4(socket: &UdpSocket, ip: Ipv4Addr) {
    let addr = ip.octets();
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        extern "C" {
            fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const u8, optlen: u32)
                -> i32;
        }
        // IPPROTO_IP=0;IP_MULTICAST_IF:Linux/Android=32,
        // macOS/iOS/BSD=9。
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const IP_MULTICAST_IF: i32 = 32;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        const IP_MULTICAST_IF: i32 = 9;
        unsafe {
            let _ = setsockopt(
                socket.as_raw_fd(),
                0,
                IP_MULTICAST_IF,
                addr.as_ptr(),
                addr.len() as u32,
            );
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        extern "system" {
            fn setsockopt(
                s: usize,
                level: i32,
                optname: i32,
                optval: *const u8,
                optlen: i32,
            ) -> i32;
        }
        const IP_MULTICAST_IF: i32 = 9;
        unsafe {
            let _ = setsockopt(
                socket.as_raw_socket() as usize,
                0,
                IP_MULTICAST_IF,
                addr.as_ptr(),
                addr.len() as i32,
            );
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (socket, addr);
}

/// 发送一份 UDP 报文;PermissionDenied 时回退临时
/// connected socket(受限环境只放行 connected UDP,
/// 回执会丢但周期宣告仍保证互发现)。
pub fn udp_send(socket: &UdpSocket, data: &[u8], target: SocketAddr) {
    match socket.send_to(data, target) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(fallback) = make_send_socket(None) {
                if fallback.connect(target).is_ok() {
                    let _ = fallback.send(data);
                }
            }
        }
        Err(_) => {}
    }
}

/// 逐网卡发送 socket 集合:随网卡集合变化增删,常驻
/// 接收回执(宣告源端口即回执目标,不能发完即关)。
#[derive(Default)]
pub struct InterfaceSockets {
    sockets: Vec<(Ipv4Addr, UdpSocket)>,
}

impl InterfaceSockets {
    pub fn new() -> Self {
        Self::default()
    }

    /// 按当前网卡集合刷新:新网卡建 socket,消失的网卡
    /// 移除,已有保留(源端口稳定,回执不断)。
    pub fn refresh(&mut self, interfaces: &[Ipv4Interface]) {
        self.sockets
            .retain(|(ip, _)| interfaces.iter().any(|i| i.addr == *ip));
        for iface in interfaces {
            if !self.sockets.iter().any(|(ip, _)| *ip == iface.addr) {
                if let Ok(sock) = make_send_socket(Some(iface.addr)) {
                    let _ = sock.set_nonblocking(true);
                    self.sockets.push((iface.addr, sock));
                }
            }
        }
    }

    pub fn get(&self, ip: Ipv4Addr) -> Option<&UdpSocket> {
        self.sockets.iter().find(|(a, _)| *a == ip).map(|(_, s)| s)
    }

    pub fn iter(&self) -> impl Iterator<Item = &UdpSocket> {
        self.sockets.iter().map(|(_, s)| s)
    }

    pub fn is_empty(&self) -> bool {
        self.sockets.is_empty()
    }

    /// 移除某网卡的 socket(接收报非瞬时错误时;下次
    /// refresh 会重建)。
    pub fn drop_socket(&mut self, ip: Ipv4Addr) {
        self.sockets.retain(|(a, _)| *a != ip);
    }

    /// 选与目标同网段的网卡 socket(扫描/回执用:源 IP
    /// 为该网段真实地址,回执回到同一 socket)。无匹配
    /// 返回 None,调用方回退 0.0.0.0 发送 socket。
    pub fn for_target(&self, interfaces: &[Ipv4Interface], target: Ipv4Addr) -> Option<&UdpSocket> {
        for iface in interfaces {
            let mask = iface.mask.unwrap_or(Ipv4Addr::new(255, 255, 255, 0));
            let m = u32::from(mask);
            if u32::from(iface.addr) & m == u32::from(target) & m {
                if let Some(sock) = self.get(iface.addr) {
                    return Some(sock);
                }
            }
        }
        None
    }
}

// ------------------------------------------------------------ 网卡枚举实现

/// getifaddrs 枚举非回环、已启用接口的 IPv4 地址+掩码(unix)。
/// 不引 libc crate:手写 extern 与结构体布局。ifaddrs 在
/// BSD/macOS/iOS 与 Linux 的字段序不同,用 cfg 分开;
/// 只读 ifa_next/ifa_flags/ifa_addr/ifa_netmask。
/// sockaddr_in 布局两边一致(sin_addr 在偏移 4)。
#[cfg(unix)]
fn unix_interface_ipv4() -> Vec<Ipv4Interface> {
    use std::ffi::{c_char, c_int, c_uint, c_void};
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[repr(C)]
    struct Ifaddrs {
        ifa_next: *mut Ifaddrs,
        ifa_name: *mut c_char,
        ifa_flags: c_uint,
        ifa_addr: *mut c_void,
        ifa_netmask: *mut c_void,
        ifa_dstaddr: *mut c_void,
        ifa_data: *mut c_void,
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    #[repr(C)]
    struct Ifaddrs {
        ifa_next: *mut Ifaddrs,
        ifa_name: *mut c_char,
        ifa_flags: c_uint,
        ifa_addr: *mut c_void,
        ifa_netmask: *mut c_void,
        ifu_broadaddr: *mut c_void,
        ifa_data: *mut c_void,
    }
    extern "C" {
        fn getifaddrs(ifap: *mut *mut Ifaddrs) -> c_int;
        fn freeifaddrs(ifa: *mut Ifaddrs);
    }
    const IFF_UP: c_uint = 0x1;
    const IFF_LOOPBACK: c_uint = 0x8;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const AF_INET: u8 = 2;
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    const AF_INET: u16 = 2;

    // sockaddr_in → IPv4(sin_addr 偏移 4,两边一致)。
    unsafe fn sockaddr_ipv4(raw: *const u8) -> Option<Ipv4Addr> {
        if raw.is_null() {
            return None;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let is_inet = *raw.add(1) == AF_INET;
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let is_inet = u16::from_ne_bytes([*raw, *raw.add(1)]) == AF_INET;
        if !is_inet {
            return None;
        }
        Some(Ipv4Addr::new(
            *raw.add(4),
            *raw.add(5),
            *raw.add(6),
            *raw.add(7),
        ))
    }

    let mut out: Vec<Ipv4Interface> = Vec::new();
    unsafe {
        let mut head: *mut Ifaddrs = std::ptr::null_mut();
        if getifaddrs(&mut head) != 0 || head.is_null() {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let entry = &*cur;
            if entry.ifa_flags & IFF_UP != 0
                && entry.ifa_flags & IFF_LOOPBACK == 0
                && !entry.ifa_addr.is_null()
            {
                if let Some(ip) = sockaddr_ipv4(entry.ifa_addr as *const u8) {
                    let mask = sockaddr_ipv4(entry.ifa_netmask as *const u8)
                        .filter(|m| !m.is_unspecified());
                    push_interface(&mut out, ip, mask);
                }
            }
            cur = entry.ifa_next;
        }
        freeifaddrs(head);
    }
    out
}

/// GetIpAddrTable 枚举全部 IPv4 地址+掩码(Windows)。
/// MIB_IPADDRROW:dwAddr/dwIndex/dwMask/dwBCastAddr/
/// dwReasmSize 各 DWORD + unused1/wType 各 WORD,共 24B;
/// dwAddr/dwMask 内存字节序即点分四段顺序。
#[cfg(windows)]
fn windows_interface_ipv4() -> Vec<Ipv4Interface> {
    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIpAddrTable(table: *mut u8, size: *mut u32, order: i32) -> u32;
    }
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const MIB_IPADDR_DISCONNECTED: u16 = 0x0008;
    const MIB_IPADDR_DELETED: u16 = 0x0040;
    let mut out: Vec<Ipv4Interface> = Vec::new();
    let mut size: u32 = 0;
    unsafe {
        // 先探所需大小,再分配读取;网卡增减时大小变化重试一次。
        for _ in 0..2 {
            let rc = GetIpAddrTable(std::ptr::null_mut(), &mut size, 0);
            if rc != ERROR_INSUFFICIENT_BUFFER || size == 0 {
                return out;
            }
            let mut buf = vec![0u8; size as usize];
            let mut buf_size = size;
            let rc = GetIpAddrTable(buf.as_mut_ptr(), &mut buf_size, 0);
            if rc == ERROR_INSUFFICIENT_BUFFER {
                size = buf_size;
                continue;
            }
            if rc != 0 || buf.len() < 4 {
                return out;
            }
            let count = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
            const ROW: usize = 24;
            for i in 0..count {
                let off = 4 + i * ROW;
                if off + ROW > buf.len() {
                    break;
                }
                let row = &buf[off..off + ROW];
                let addr = Ipv4Addr::new(row[0], row[1], row[2], row[3]);
                let mask = Ipv4Addr::new(row[8], row[9], row[10], row[11]);
                let w_type = u16::from_ne_bytes([row[22], row[23]]);
                if w_type & (MIB_IPADDR_DISCONNECTED | MIB_IPADDR_DELETED) != 0 {
                    continue;
                }
                push_interface(
                    &mut out,
                    addr,
                    if mask.is_unspecified() {
                        None
                    } else {
                        Some(mask)
                    },
                );
            }
            return out;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{build_announce, DatagramOutcome, DiscoveryTracker};
    use crate::identity::{
        build_cert_der, cert_pem_encode, fingerprint_of_cert_der, key_pem_encode, Identity,
    };
    use std::time::Duration;

    fn iface(a: &str, mask: Option<&str>) -> Ipv4Interface {
        Ipv4Interface {
            addr: a.parse().unwrap(),
            mask: mask.map(|m| m.parse().unwrap()),
        }
    }

    fn test_identity(device_id: &str, scalar_last: u8) -> Identity {
        let mut scalar = [0u8; 32];
        scalar[31] = scalar_last;
        let cert_der = build_cert_der(&scalar, device_id, 1_700_000_000_000, 1_700_000_000)
            .expect("build cert");
        Identity {
            device_id: device_id.to_string(),
            device_name: device_id.to_string(),
            device_model: "Test".to_string(),
            cert_pem: cert_pem_encode(&cert_der),
            key_pem: key_pem_encode(&scalar).expect("key pem"),
            fingerprint: fingerprint_of_cert_der(&cert_der),
        }
    }

    #[test]
    fn announce_plan_per_interface_broadcast_and_multicast() {
        // 多网卡:Wi-Fi /24 + 有线 /16 + 无掩码 VPN。
        let ifaces = vec![
            iface("192.168.1.5", Some("255.255.255.0")),
            iface("10.20.3.4", Some("255.255.0.0")),
            iface("172.16.8.9", None),
        ];
        let plan = announce_plan(&ifaces, 47521);
        let has = |bind: &str, target: &str| {
            plan.contains(&AnnounceSend {
                bind: Some(bind.parse().unwrap()),
                target: target.parse().unwrap(),
            })
        };
        // 每张网卡:定向广播(真实掩码)+受限广播+组播,源 IP 绑定该网卡。
        assert!(has("192.168.1.5", "192.168.1.255:47521"));
        assert!(has("192.168.1.5", "255.255.255.255:47521"));
        assert!(has("192.168.1.5", "239.255.42.99:47521"));
        assert!(has("10.20.3.4", "10.20.255.255:47521"));
        assert!(has("10.20.3.4", "255.255.255.255:47521"));
        assert!(has("10.20.3.4", "239.255.42.99:47521"));
        // 无掩码按 /24 猜定向广播。
        assert!(has("172.16.8.9", "172.16.8.255:47521"));
        assert_eq!(plan.len(), 9);
        // 无网卡信息回退单 socket。
        let fallback = announce_plan(&[], 47521);
        assert_eq!(fallback.len(), 2);
        assert!(fallback.iter().all(|s| s.bind.is_none()));
    }

    #[test]
    fn scan_ranges_use_real_masks() {
        // /20 网段非纯单播平台钳到本机所在 /22;纯单播扫满 /20。
        let ifaces = vec![iface("192.168.32.197", Some("255.255.240.0"))];
        assert_eq!(
            scan_ranges(&ifaces, false, false),
            vec![(discovery::addr_to_int("192.168.32.0"), 10)]
        );
        assert_eq!(
            scan_ranges(&ifaces, true, false),
            vec![(discovery::addr_to_int("192.168.32.0"), 12)]
        );
    }

    #[test]
    fn transient_recv_error_classification() {
        assert!(is_transient_recv_error(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
        assert!(is_transient_recv_error(&io::Error::from(
            io::ErrorKind::ConnectionReset
        )));
        assert!(!is_transient_recv_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }

    #[test]
    fn loopback_bidirectional_discovery() {
        // 两端各绑 0.0.0.0 监听(系统分配端口)+ 绑定回环
        // 源 IP 的发送 socket,走真实 UDP 回环:
        // A 宣告 → B 监听收到并接受 → B 回执 A 发送端口 →
        // A 接受。模拟 Windows 广播宣告/iOS 单播扫描的
        // 双向可见路径(不扫真实网段)。
        let loopback = vec![iface("127.0.0.1", Some("255.0.0.0"))];
        let listen_a = bind_discovery_socket(0, false, &loopback).unwrap();
        let listen_b = bind_discovery_socket(0, false, &loopback).unwrap();
        let port_a = listen_a.local_addr().unwrap().port();
        let port_b = listen_b.local_addr().unwrap().port();
        assert_ne!(port_a, port_b);
        for s in [&listen_a, &listen_b] {
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        }
        let send_a = make_send_socket(Some(Ipv4Addr::LOCALHOST)).unwrap();
        let send_b = make_send_socket(Some(Ipv4Addr::LOCALHOST)).unwrap();
        send_a
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();

        let id_a = test_identity("win-0001", 11);
        let id_b = test_identity("ios-0001", 12);
        let mut tracker_a = DiscoveryTracker::new("win-0001");
        let mut tracker_b = DiscoveryTracker::new("ios-0001");
        let now = 1_700_000_000_000i64;

        // A → B 宣告(目标为 B 监听口,同广播/扫描到达形态)。
        // 用 connected 发送:部分受限环境(沙箱防火墙)只放行
        // connected UDP,未连接 send_to 报 PermissionDenied
        // 后 udp_send 回退临时 socket,回执会发往临时端口。
        let announce_a = build_announce(&id_a, 47520, now).unwrap();
        send_a
            .connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port_b)))
            .unwrap();
        send_a.send(&announce_a).unwrap();
        let mut buf = [0u8; 65536];
        let (n, src) = listen_b.recv_from(&mut buf).unwrap();
        assert_eq!(src.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        let outcome = tracker_b.handle_datagram(&buf[..n], "127.0.0.1", src.port(), now);
        let reply_due = match outcome {
            DatagramOutcome::Accepted {
                device,
                is_new,
                reply_due,
                ..
            } => {
                assert!(is_new);
                assert_eq!(device.device_id(), "win-0001");
                reply_due
            }
            other => panic!("B 应接受 A 宣告: {other:?}"),
        };
        assert!(reply_due, "首份宣告应触发回执");

        // B 回执到 A 的发送端口(源端口即回执目标;经 B
        // 监听 socket 回发,与手动重扫借监听 socket 同形态,
        // connected 的 A 只收该端点报文)。
        let announce_b = build_announce(&id_b, 47520, now).unwrap();
        listen_b.connect(src).unwrap();
        listen_b.send(&announce_b).unwrap();
        let _ = &send_b;
        let (n, src_b) = send_a.recv_from(&mut buf).unwrap();
        assert_eq!(src_b.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        match tracker_a.handle_datagram(&buf[..n], "127.0.0.1", src_b.port(), now) {
            DatagramOutcome::Accepted { device, is_new, .. } => {
                assert!(is_new);
                assert_eq!(device.device_id(), "ios-0001");
            }
            other => panic!("A 应接受 B 回执: {other:?}"),
        }
        // 双向可见。
        assert_eq!(tracker_a.current().len(), 1);
        assert_eq!(tracker_b.current().len(), 1);
    }

    #[test]
    fn interface_sockets_refresh_keeps_existing() {
        let mut sockets = InterfaceSockets::new();
        sockets.refresh(&[iface("127.0.0.1", Some("255.0.0.0"))]);
        let port = sockets
            .get(Ipv4Addr::LOCALHOST)
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // 同集合刷新保留原 socket(源端口不变)。
        sockets.refresh(&[iface("127.0.0.1", Some("255.0.0.0"))]);
        assert_eq!(
            sockets
                .get(Ipv4Addr::LOCALHOST)
                .unwrap()
                .local_addr()
                .unwrap()
                .port(),
            port
        );
        // 网卡消失则移除。
        sockets.refresh(&[]);
        assert!(sockets.is_empty());
    }
}
