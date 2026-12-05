use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

// 拦截非公网地址，避免外部资源请求指向本机、内网或保留网段。
pub(crate) fn blocked_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => blocked_ipv4(*ip),
        IpAddr::V6(ip) => {
            // IPv4 映射地址按其内嵌 IPv4 判定。
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return blocked_ipv4(mapped);
            }
            match ip.segments() {
                // 保留标准 NAT64 前缀，检查它实际访问的 IPv4 地址。
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
                    blocked_ipv4(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low)))
                }
                // Teredo、基准测试、文档和 6to4 地址。
                [0x2001, 0 | 2 | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..] => true,
                // 其余地址应为 2000::/3 全局单播地址。
                [head, ..] => head & 0xe000 != 0x2000,
            }
        }
    }
}

fn blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [first, second, third, fourth] = ip.octets();
    matches!(first, 0 | 10 | 127) // 本网络、10/8 私有、回环
        || first == 100 && second & 0xc0 == 0x40 // 100.64/10 运营商级 NAT
        || first == 169 && second == 254 // 169.254/16 链路本地
        || first == 172 && second & 0xf0 == 0x10 // 172.16/12 私有
        || first == 192 && second == 0 && third == 0 && !matches!(fourth, 9 | 10) // IETF 协议分配
        || first == 192 && second == 168 // 192.168/16 私有
        || first == 198 && second & 0xfe == 18 // 198.18/15 基准测试
        || ip.is_documentation() // 文档示例
        || first >= 224 // 224/4 组播与 240/4 保留
}

// 返回通过校验的 DNS 地址，交由客户端按 URL 决定端口。
pub(crate) async fn resolve_public_addresses(host: &str) -> io::Result<Vec<SocketAddr>> {
    let public: Vec<_> = tokio::net::lookup_host((host, 0))
        .await?
        .filter(|address| !blocked_ip(&address.ip()))
        .collect();
    if public.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "外部资源域名没有可用的公网地址",
        ));
    }
    Ok(public)
}

#[derive(Clone, Copy)]
pub(crate) struct PublicAddressResolver;

impl Resolve for PublicAddressResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = resolve_public_addresses(name.as_str()).await?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}
