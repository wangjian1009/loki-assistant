//! iroh 控制面协议定义。
//!
//! 本文件在节点侧 `services/webdav/src/protocol.rs` 与控制端
//! `services/src/modules/webdav/protocol.rs` 各存一份，**两份必须逐字节相同**，
//! `diff` 两个文件应当没有输出。协议同时定义节点与控制端两种角色，每一侧只使用
//! 其中一种，另一种角色的入口仅供该侧测试扮演对端，因此整个模块关闭 `dead_code`。
//!
//! ALPN、消息的 serde 表示、HMAC 域分隔字符串、`digest` 编码与 `valid_path` /
//! `valid_name` 的判定必须两侧一致：任一侧单独漂移都会让文件同步进入无限重传或
//! 反复删建，而握手与解析仍然成功，故障不会自己暴露。两侧的 `protocol_conformance`
//! 测试把这些期望值固定为字面量，改动编码或判定规则会同时挂掉两边的测试。
#![allow(dead_code)]

use std::{collections::BTreeMap, io, net::IpAddr, path::Path, time::Duration};

use anyhow::{Result, bail, ensure};
use cap_std::fs::Dir;
use hmac::{Hmac, Mac};
use iroh::{
    Endpoint, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

pub const ALPN: &[u8] = b"loki-assistant/webdav/2";
const MAX_FRAME: usize = 16 * 1024 * 1024;

pub const SERVICE_TYPE: &str = "loki-webdav";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub service_type: String,
    pub node_id: EndpointId,
    #[serde(flatten)]
    pub connection: ConnectionInfo,
}

#[derive(Serialize, Deserialize)]
pub struct Announcement {
    pub node: Node,
    pub proof: [u8; 32],
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryChanged {
    pub name: String,
}

type Authentication = Hmac<Sha256>;

fn keyed(token: &str) -> Authentication {
    Authentication::new_from_slice(token.as_bytes()).expect("HMAC accepts arbitrary key lengths")
}

pub fn controller_key(relay: &RelayUrl, token: &str) -> SecretKey {
    let mut key = keyed(token);
    key.update(b"loki-assistant/webdav/2 controller endpoint\0");
    key.update(relay.as_str().as_bytes());
    SecretKey::from_bytes(&key.finalize().into_bytes().into())
}

fn announcement_mac(connection: &Connection, token: &str) -> Result<Authentication> {
    let mut channel = [0; 32];
    connection
        .export_keying_material(&mut channel, b"loki-assistant/webdav/2 announcement", b"")
        .map_err(|_| anyhow::anyhow!("无法获取 WebDAV 上线会话的认证信息"))?;
    let mut mac = keyed(token);
    mac.update(b"loki-assistant/webdav/2 node proof\0");
    mac.update(&channel);
    Ok(mac)
}

impl Announcement {
    pub fn new(connection: &Connection, token: &str, node: Node) -> Result<Self> {
        let proof = announcement_mac(connection, token)?
            .finalize()
            .into_bytes()
            .into();
        Ok(Self { node, proof })
    }

    pub fn verify(self, connection: &Connection, token: &str) -> Result<Node> {
        ensure!(
            self.node.service_type == SERVICE_TYPE
                && self.node.node_id == connection.remote_id()
                && self.node.connection.port != 0,
            "WebDAV 节点声明无效"
        );
        announcement_mac(connection, token)?
            .verify_slice(&self.proof)
            .map_err(|_| anyhow::anyhow!("WebDAV 节点认证失败"))?;
        Ok(self.node)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    pub name: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Entry {
    Directory,
    File(String),
}

pub type Inventory = BTreeMap<String, Entry>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ip: Option<IpAddr>,
    pub port: u16,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Configure(Vec<Directory>),
    CreateDirectory(Directory),
    SetPassword(Directory),
}

#[derive(Serialize, Deserialize)]
pub enum Response {
    Announced,
    Configured,
    Rejected { reason: String },
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.starts_with(".loki-webdav-")
                && !part.contains(['\\', '\0'])
        })
}

pub fn digest(mut reader: impl io::Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut reader, &mut hash)?;
    Ok(hex::encode(hash.finalize()))
}

pub fn inventory(root: &Dir) -> Result<Inventory> {
    fn scan(root: &Dir, prefix: &str, result: &mut Inventory) -> Result<()> {
        for entry in root.entries()? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !valid_path(&name) {
                continue;
            }
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let dir = entry.open_dir()?;
                scan(&dir, &path, result)?;
                result.insert(path, Entry::Directory);
            } else if kind.is_file() {
                result.insert(path, Entry::File(digest(entry.open()?)?));
            }
        }
        Ok(())
    }
    let mut result = Inventory::new();
    scan(root, "", &mut result)?;
    Ok(result)
}

pub async fn endpoint(
    secret: SecretKey,
    relay: RelayUrl,
    token: &str,
    listen: bool,
) -> Result<Endpoint> {
    ensure!(!token.is_empty(), "缺少中转令牌");
    let relays: RelayMap = [relay].into_iter().collect();
    let mut builder = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(relays.with_auth_token(token.to_owned())))
        .clear_ip_transports();
    if listen {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    Ok(builder.secret_key(secret).bind().await?)
}

pub async fn read_frame<T: DeserializeOwned>(input: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let len = input.read_u32().await? as usize;
    ensure!(len <= MAX_FRAME, "协议消息过大");
    let mut data = vec![0; len];
    input.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}

pub async fn write_frame<T: Serialize>(
    output: &mut (impl AsyncWrite + Unpin),
    value: &T,
) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= MAX_FRAME, "协议消息过大");
    output.write_u32(data.len() as u32).await?;
    output.write_all(&data).await?;
    Ok(())
}

pub struct Client(Connection);

impl Client {
    pub fn new(connection: Connection) -> Self {
        Self(connection)
    }

    async fn start(&self, request: Request) -> Result<(SendStream, RecvStream)> {
        let (send, recv) = timeout(Duration::from_secs(10), async {
            let (mut send, recv) = self.0.open_bi().await?;
            write_frame(&mut send, &request).await?;
            Ok::<_, anyhow::Error>((send, recv))
        })
        .await??;
        Ok((send, recv))
    }

    pub async fn configure(&self, directories: Vec<Directory>) -> Result<()> {
        self.configure_request(Request::Configure(directories))
            .await
    }

    pub async fn create_directory(&self, directory: Directory) -> Result<()> {
        self.configure_request(Request::CreateDirectory(directory))
            .await
    }

    pub async fn set_password(&self, directory: Directory) -> Result<()> {
        self.configure_request(Request::SetPassword(directory))
            .await
    }

    async fn configure_request(&self, request: Request) -> Result<()> {
        let (mut send, mut recv) = self.start(request).await?;
        send.finish()?;
        match timeout(Duration::from_secs(60), read_frame(&mut recv)).await?? {
            Response::Configured => Ok(()),
            Response::Rejected { reason } => bail!("{reason}"),
            _ => bail!("配置响应无效"),
        }
    }
}

pub fn open_dir(path: &Path) -> io::Result<Dir> {
    Dir::open_ambient_dir(path, cap_std::ambient_authority())
}

/// 一致性测试：把线上格式与共享判定的期望值固定为字面量。
///
/// 节点侧与控制端各持一份 `protocol.rs`，两份文件逐字节相同，因此这组断言在两侧
/// 都会执行。任一侧单独改动编码、HMAC 域分隔字符串或判定规则，都会立刻挂掉该侧
/// 测试，而不会等到生产环境表现为无限重传或反复删建。
#[cfg(test)]
mod protocol_conformance {
    use super::*;

    #[test]
    fn wire_constants_are_pinned() {
        assert_eq!(ALPN, b"loki-assistant/webdav/2");
        assert_eq!(SERVICE_TYPE, "loki-webdav");
        assert_eq!(MAX_FRAME, 16 * 1024 * 1024);
    }

    #[test]
    fn digest_is_sha256_hex() {
        assert_eq!(
            digest(b"".as_slice()).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            digest(b"loki".as_slice()).unwrap(),
            "982945308d3682d16636fd628c314e293499e99c00120acd9b693f5ab16e1648"
        );
        assert_eq!(
            digest(b"hello world".as_slice()).unwrap(),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn controller_key_derivation_is_pinned() {
        let relay: RelayUrl = "https://relay.example.net/".parse().unwrap();
        let key = controller_key(&relay, "tok");
        assert_eq!(
            hex::encode(key.to_bytes()),
            "1fb6e85535d08fb2186f755c3499a411d987d45322222974781e590629915a49"
        );
        assert_eq!(
            hex::encode(key.public().as_bytes()),
            "b22f62fb992b5e4caf636b4a3227c7f63b6b8e14d2099a8d8ade3fd1e97fe26a"
        );
    }

    #[test]
    fn control_message_encoding_is_pinned() {
        let directory = Directory {
            name: "notes".into(),
            password: "pw".into(),
        };
        assert_eq!(
            serde_json::to_string(&Request::Configure(vec![directory.clone()])).unwrap(),
            r#"{"Configure":[{"name":"notes","password":"pw"}]}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::CreateDirectory(directory.clone())).unwrap(),
            r#"{"CreateDirectory":{"name":"notes","password":"pw"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Request::SetPassword(directory)).unwrap(),
            r#"{"SetPassword":{"name":"notes","password":"pw"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Response::Announced).unwrap(),
            r#""Announced""#
        );
        assert_eq!(
            serde_json::to_string(&Response::Configured).unwrap(),
            r#""Configured""#
        );
        assert_eq!(
            serde_json::to_string(&Response::Rejected { reason: "r".into() }).unwrap(),
            r#"{"Rejected":{"reason":"r"}}"#
        );
        assert_eq!(
            serde_json::to_string(&DirectoryChanged {
                name: "notes".into()
            })
            .unwrap(),
            r#"{"name":"notes"}"#
        );
    }

    #[test]
    fn inventory_entry_encoding_is_pinned() {
        assert_eq!(
            serde_json::to_string(&Entry::Directory).unwrap(),
            r#""Directory""#
        );
        assert_eq!(
            serde_json::to_string(&Entry::File("abc".into())).unwrap(),
            r#"{"File":"abc"}"#
        );
    }

    #[test]
    fn announcement_flattens_connection_info() {
        let node = Node {
            service_type: SERVICE_TYPE.into(),
            node_id: SecretKey::from_bytes(&[7; 32]).public(),
            connection: ConnectionInfo {
                public_ip: Some("203.0.113.9".parse().unwrap()),
                port: 47322,
            },
        };
        assert_eq!(
            serde_json::to_string(&node).unwrap(),
            r#"{"service_type":"loki-webdav","node_id":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","public_ip":"203.0.113.9","port":47322}"#
        );
        let announcement = Announcement {
            node,
            proof: [3; 32],
        };
        assert_eq!(
            serde_json::to_string(&announcement).unwrap(),
            concat!(
                r#"{"node":{"service_type":"loki-webdav","node_id":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","#,
                r#""public_ip":"203.0.113.9","port":47322},"proof":[3,3,3,3,3,3,3,3,3,3,3,3,3,3,3,3,"#,
                r#"3,3,3,3,3,3,3,3,3,3,3,3,3,3,3,3]}"#
            )
        );
        // public_ip 缺省时不出现在序列化结果里，两侧必须一致。
        let bare = Node {
            service_type: SERVICE_TYPE.into(),
            node_id: SecretKey::from_bytes(&[7; 32]).public(),
            connection: ConnectionInfo {
                public_ip: None,
                port: 1,
            },
        };
        assert_eq!(
            serde_json::to_string(&bare).unwrap(),
            r#"{"service_type":"loki-webdav","node_id":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","port":1}"#
        );
    }

    #[tokio::test]
    async fn frame_is_length_prefixed_json() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &Response::Announced)
            .await
            .unwrap();
        assert_eq!(hex::encode(&buffer), "0000000b22416e6e6f756e63656422");
        let decoded: Response = read_frame(&mut buffer.as_slice()).await.unwrap();
        assert!(matches!(decoded, Response::Announced));
    }

    /// `deny_unknown_fields` 只在反序列化时生效，序列化测试覆盖不到，必须单独固定。
    #[test]
    fn unknown_field_handling_is_pinned() {
        const NODE_ID: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
        // Node 把 ConnectionInfo flatten 展开，而 serde 在 flatten 路径上不支持
        // deny_unknown_fields，因此节点声明允许携带未知字段并被静默吸收。
        // 两侧必须一致，否则一侧会拒绝对端本来能接受的声明。
        let flattened: Node = serde_json::from_str(&format!(
            r#"{{"service_type":"loki-webdav","node_id":"{NODE_ID}","port":1,"extra":true}}"#
        ))
        .unwrap();
        assert_eq!(flattened.connection.port, 1);
        assert!(serde_json::from_str::<DirectoryChanged>(r#"{"name":"notes","extra":1}"#).is_err());
        assert!(serde_json::from_str::<DirectoryChanged>(r#"{"name":"notes"}"#).is_ok());
        assert!(
            serde_json::from_str::<Directory>(r#"{"name":"notes","password":"pw","extra":1}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<Directory>(r#"{"name":"notes","password":"pw"}"#).is_ok());
    }

    #[test]
    fn name_rules_are_pinned() {
        assert!(valid_name("notes"));
        assert!(valid_name("a-b_c9"));
        assert!(!valid_name(""));
        assert!(!valid_name(&"a".repeat(65)));
        assert!(!valid_name("a b"));
        assert!(!valid_name("a.b"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("笔记"));
    }

    #[test]
    fn path_rules_are_pinned() {
        assert!(valid_path("notes.txt"));
        assert!(valid_path("a/b/c.txt"));
        assert!(!valid_path(""));
        assert!(!valid_path("/a"));
        assert!(!valid_path("a/"));
        assert!(!valid_path("a//b"));
        assert!(!valid_path("."));
        assert!(!valid_path("a/./b"));
        assert!(!valid_path("a/../b"));
        assert!(!valid_path(".loki-webdav-tmp"));
        assert!(!valid_path("a/.loki-webdav-staged/x"));
        assert!(!valid_path("a\\b"));
        assert!(!valid_path("a\0b"));
    }
}
