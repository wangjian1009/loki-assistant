use std::{collections::BTreeMap, io, net::IpAddr, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::Dir;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Mutex,
    time::timeout,
};

pub const ALPN: &[u8] = b"loki-assistant/webdav/1";
const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployConfig {
    pub secret_key: String,
    pub controller_id: String,
    pub relay_url: Option<String>,
    pub relay_token: Option<String>,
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
    pub public_ip: Option<IpAddr>,
    pub port: u16,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Report(ConnectionInfo),
    Configure(Vec<Directory>),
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
    Configuration(Vec<Directory>),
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

pub fn decode_secret(value: &str) -> Result<SecretKey> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(value, &mut bytes).context("部署私钥格式无效")?;
    Ok(SecretKey::from_bytes(&bytes))
}

pub async fn endpoint(
    secret: SecretKey,
    relay_url: Option<&str>,
    relay_token: Option<&str>,
    listen: bool,
) -> Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::N0);
    if let Some(url) = relay_url {
        let relay: RelayUrl = url.parse().map_err(|_| anyhow::anyhow!("中转地址无效"))?;
        let mut relays: RelayMap = [relay].into_iter().collect();
        if let Some(token) = relay_token {
            relays = relays.with_auth_token(token.to_owned());
        }
        builder = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Custom(relays))
            .clear_ip_transports();
    }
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

pub fn peer_address(node: EndpointId, relay_url: Option<&str>) -> Result<EndpointAddr> {
    let addr = EndpointAddr::new(node);
    match relay_url {
        Some(url) => {
            Ok(addr.with_relay_url(url.parse().map_err(|_| anyhow::anyhow!("中转地址无效"))?))
        }
        None => Ok(addr),
    }
}

pub struct Client {
    endpoint: Endpoint,
    addr: EndpointAddr,
    connection: Mutex<Option<Connection>>,
}

impl Client {
    pub async fn connect(
        secret: SecretKey,
        node: EndpointId,
        relay_url: Option<&str>,
        relay_token: Option<&str>,
    ) -> Result<Self> {
        let addr = peer_address(node, relay_url)?;
        Self::with_addr(secret, addr, relay_url, relay_token).await
    }

    pub async fn with_addr(
        secret: SecretKey,
        addr: EndpointAddr,
        relay_url: Option<&str>,
        relay_token: Option<&str>,
    ) -> Result<Self> {
        Ok(Self {
            endpoint: endpoint(secret, relay_url, relay_token, true).await?,
            addr,
            connection: Mutex::new(None),
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    async fn start(&self, request: Request) -> Result<(SendStream, RecvStream)> {
        let connection = {
            let mut cached = self.connection.lock().await;
            if let Some(connection) = cached
                .as_ref()
                .filter(|connection| connection.close_reason().is_none())
            {
                connection.clone()
            } else {
                let connection = timeout(
                    Duration::from_secs(15),
                    self.endpoint.connect(self.addr.clone(), ALPN),
                )
                .await??;
                *cached = Some(connection.clone());
                connection
            }
        };
        let (mut send, recv) = timeout(Duration::from_secs(10), connection.open_bi()).await??;
        write_frame(&mut send, &request).await?;
        Ok((send, recv))
    }

    pub async fn configure(&self, directories: Vec<Directory>) -> Result<()> {
        let (mut send, mut recv) = self.start(Request::Configure(directories)).await?;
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
