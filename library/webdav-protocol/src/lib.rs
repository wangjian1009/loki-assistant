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
#[serde(deny_unknown_fields)]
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
    Watch {
        name: String,
        password: String,
        since: Option<String>,
    },
    Dav {
        name: String,
        password: String,
        method: String,
        path: String,
        if_match: Option<String>,
        if_none_match: Option<String>,
        only_empty_directory: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub enum Response {
    Announced,
    Configured,
    Snapshot {
        revision: String,
        entries: Inventory,
    },
    Unchanged,
    Dav {
        status: u16,
    },
    Rejected {
        reason: String,
    },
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

pub fn revision(entries: &Inventory) -> Result<String> {
    Ok(digest(serde_json::to_vec(entries)?.as_slice())?)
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

    pub async fn watch(
        &self,
        name: &str,
        password: &str,
        since: Option<String>,
    ) -> Result<Option<(String, Inventory)>> {
        let (mut send, mut recv) = self
            .start(Request::Watch {
                name: name.into(),
                password: password.into(),
                since,
            })
            .await?;
        send.finish()?;
        match timeout(Duration::from_secs(40), read_frame(&mut recv)).await?? {
            Response::Snapshot { revision, entries } => Ok(Some((revision, entries))),
            Response::Unchanged => Ok(None),
            Response::Rejected { reason } => bail!("{reason}"),
            _ => bail!("文件变化响应无效"),
        }
    }

    pub async fn dav(
        &self,
        request: Request,
        upload: Option<tokio::fs::File>,
    ) -> Result<(u16, RecvStream)> {
        ensure!(matches!(request, Request::Dav { .. }), "无效的 WebDAV 请求");
        let (mut send, mut recv) = self.start(request).await?;
        if let Some(mut file) = upload {
            tokio::io::copy(&mut file, &mut send).await?;
        }
        send.finish()?;
        match timeout(Duration::from_secs(60), read_frame(&mut recv)).await?? {
            Response::Dav { status } => Ok((status, recv)),
            Response::Rejected { reason } => bail!("{reason}"),
            _ => bail!("WebDAV 响应无效"),
        }
    }
}

pub fn open_dir(path: &Path) -> io::Result<Dir> {
    Dir::open_ambient_dir(path, cap_std::ambient_authority())
}
