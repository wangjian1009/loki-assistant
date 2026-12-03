//! 三诺 SN 协议（帧头 `53 4E`，即 ASCII "SN"）。
//!
//! 帧格式与指令语义来自真机 HCI 抓包逆向，厂商未公开文档。结构如下：
//!
//! ```text
//! 53 4E │ LEN │ 20 XX │ CMD │ ARGS… │ CKS
//! ```
//!
//! `LEN` 自 `20` 字节起算并包含 `CKS`；`CKS` 为 `LEN` 与其后除 `CKS` 外
//! 各字节的累加和低 8 位。抓包所见帧全部符合此规则。
//!
//! 已确认的命令：
//! - `0x0c` 时间握手，请求 ARGS 为 `00 00`，设备回报 6 字节时间戳
//! - `0x06` 校时，ARGS 为 6 字节时间戳
//! - `0x05` 历史，ARGS 首字节为子命令：`01` 概要、`02` 详情查询
//!
//! 概要响应按槽位各回报一条 7 字节记录：2 字节槽位标识（`00 00` 血糖、
//! `00 01` 尿酸）、4 字节固定标志（抓包恒为 `04 00 01 00`，含义未确认）、
//! 1 字节该槽位累计测量次数（即最新一条的序号）。详情查询按槽位与序号回报
//! 单次测量的时刻和读数，序号在各槽位内独立递增。
//!
//! 时间戳为 `YY MM DD HH MM SS` 各一字节二进制，设备本地时间、不含时区。

use chrono::{Datelike, Local, TimeZone, Timelike};

use crate::health::Metric;
use crate::health::device::DeviceType;
use crate::health::protocol::{DeviceTransport, Protocol, Reading, Session, SessionAction};

/// 帧头，ASCII "SN"。
const HEADER: [u8; 2] = [0x53, 0x4e];
/// 帧内固定会话头首字节。
const SESSION: u8 = 0x20;
/// `LEN` 的最小取值：`20 XX CMD CKS` 四字节。
const MIN_BODY: usize = 4;

const CMD_TIME_QUERY: u8 = 0x0c;
const CMD_TIME_SET: u8 = 0x06;
const CMD_HISTORY: u8 = 0x05;

/// 历史子命令：概要，按槽位回报最新一条记录的计数。
const SUB_SUMMARY: u8 = 0x01;
/// 历史子命令：详情查询，按序号回报单次测量的时刻和读数。
const SUB_DETAIL: u8 = 0x02;

/// 概要请求的固定 ARGS，取自抓包。
const SUMMARY_ARGS: [u8; 4] = [SUB_SUMMARY, 0x00, 0x00, 0x00];
/// 概要响应中每条槽位记录的字节数。
const RECORD_LEN: usize = 7;
/// 尿酸槽位标识，取自抓包。血糖槽位 `00 00` 的详情读数编码未验证，暂不读取。
const SLOT_URIC_ACID: [u8; 2] = [0x00, 0x01];
/// 详情响应 ARGS 中测量时刻的字节偏移，由 2026-12-03 抓包样本确认。
const DETAIL_TIME_OFFSET: usize = 3;
/// 详情响应 ARGS 中读数的字节偏移，由 2026-12-03 尿酸 278 µmol/L 样本与
/// 小程序显示值对照确认。
const DETAIL_VALUE_OFFSET: usize = 16;

/// 收发数据的 GATT 服务，抓包所见属性为写无响应 + 通知。
const SERVICE_UUID: u16 = 0xffb0;
/// EA-19 真机广播中的厂商数据标识。
const ADVERTISED_COMPANY_ID: u16 = 0x0504;
/// 广播名前缀，其后为设备序列号，作为不随蓝牙地址轮换的稳定身份。
const SERIAL_NAME_PREFIX: &str = "SN-";
/// 服务内承载协议帧的特征值，写入与通知共用。
const CHARACTERISTIC_UUID: &str = "FFB2";
/// 抓包中手机侧协商的 MTU。概要响应单帧 23 字节，超出默认 ATT 载荷。
const MTU: u32 = 247;

/// 一个已校验的协议帧。
struct Frame {
    cmd: u8,
    args: Vec<u8>,
}

/// 组装一帧并计算校验和。
fn build_frame(cmd: u8, args: &[u8]) -> Vec<u8> {
    // LEN 覆盖 `20 XX CMD ARGS CKS`
    let len = (args.len() + 4) as u8;
    let mut frame = Vec::with_capacity(usize::from(len) + 3);
    frame.extend_from_slice(&HEADER);
    frame.push(len);
    frame.push(SESSION);
    // XX 字节：抓包中手机侧发出的帧恒为 0x00
    frame.push(0x00);
    frame.push(cmd);
    frame.extend_from_slice(args);
    let sum: u32 = frame[2..].iter().map(|byte| u32::from(*byte)).sum();
    frame.push((sum & 0xff) as u8);
    frame
}

/// 组装详情查询请求。序号为 3 字节大端，末尾固定填充取自抓包。
fn build_detail_request(seq: u32) -> Vec<u8> {
    let mut args = Vec::with_capacity(8);
    args.push(SUB_DETAIL);
    args.extend_from_slice(&SLOT_URIC_ACID);
    args.extend_from_slice(&seq.to_be_bytes()[1..]);
    args.extend_from_slice(&[0x00, 0x00]);
    build_frame(CMD_HISTORY, &args)
}

/// 手机当前本地时间的 6 字节时间戳。
fn current_timestamp() -> [u8; 6] {
    let now = Local::now();
    [
        (now.year() % 100) as u8,
        now.month() as u8,
        now.day() as u8,
        now.hour() as u8,
        now.minute() as u8,
        now.second() as u8,
    ]
}

/// 6 字节设备本地时间戳转 UTC 毫秒。字段无效（含全零）时返回 `None`。
fn decode_timestamp(bytes: &[u8]) -> Option<i64> {
    let datetime = Local
        .with_ymd_and_hms(
            2000 + i32::from(bytes[0]),
            u32::from(bytes[1]),
            u32::from(bytes[2]),
            u32::from(bytes[3]),
            u32::from(bytes[4]),
            u32::from(bytes[5]),
        )
        .single()?;
    Some(datetime.timestamp_millis())
}

/// 从缓冲中切出所有完整帧并消耗对应字节。
///
/// 允许字节分片到达与多帧粘连；帧头之前的噪声字节直接丢弃。
/// 校验和不符视为帧定界错误，返回错误而不是静默跳过，便于核对协议。
fn drain(buffer: &mut Vec<u8>) -> Result<Vec<Frame>, String> {
    let mut frames = Vec::new();
    loop {
        match buffer.windows(2).position(|window| window == HEADER) {
            Some(skip) => {
                if skip > 0 {
                    buffer.drain(..skip);
                }
            }
            None => {
                // 尾字节可能是跨包帧头的前半，保留它
                if buffer.last() == Some(&HEADER[0]) {
                    let last = buffer.len() - 1;
                    buffer.drain(..last);
                } else {
                    buffer.clear();
                }
                return Ok(frames);
            }
        }
        // 帧头 + LEN 尚未到齐，等后续字节
        if buffer.len() < 3 {
            return Ok(frames);
        }
        let body_len = usize::from(buffer[2]);
        if body_len < MIN_BODY {
            return Err(format!("帧长度无效：{}", body_len));
        }
        let total = body_len + 3;
        if buffer.len() < total {
            return Ok(frames);
        }
        let sum: u32 = buffer[2..total - 1]
            .iter()
            .map(|byte| u32::from(*byte))
            .sum();
        if (sum & 0xff) as u8 != buffer[total - 1] {
            return Err(format!(
                "帧校验和不符：期望 {:02x}，实际 {:02x}",
                (sum & 0xff) as u8,
                buffer[total - 1]
            ));
        }
        frames.push(Frame {
            cmd: buffer[5],
            args: buffer[6..total - 1].to_vec(),
        });
        buffer.drain(..total);
    }
}

/// 解析概要响应，返回尿酸槽位的最新测量序号。
///
/// 概要不含读数与时刻，末字节计数随每次新测量递增（2026-12-02 与 12-03
/// 两日抓包对照确认）。无尿酸槽位记录时返回 `None`。
fn parse_summary(args: &[u8]) -> Result<Option<u32>, String> {
    if args.len() < 2 {
        return Err(format!("概要响应过短：{} 字节", args.len()));
    }
    // ARGS 首字节为子命令；次字节为槽位条数
    let count = usize::from(args[1]);
    let body = &args[2..];
    if body.len() < count * RECORD_LEN {
        return Err(format!(
            "概要响应声明 {} 条记录，实到 {} 字节",
            count,
            body.len()
        ));
    }
    Ok(body[..count * RECORD_LEN]
        .chunks_exact(RECORD_LEN)
        .find(|record| record[..2] == SLOT_URIC_ACID)
        .map(|record| u32::from(record[RECORD_LEN - 1])))
}

/// 解析详情响应，返回序号 `seq` 对应的尿酸读数。
///
/// 时刻无效或读数为 0 视为设备中已无该序号的记录，返回 `None`，
/// 由时序按读完收尾而不是报错。
fn parse_detail(args: &[u8], seq: u32) -> Option<Reading> {
    if args.first() != Some(&SUB_DETAIL) || args.len() < DETAIL_VALUE_OFFSET + 2 {
        return None;
    }
    let measured_at_ms = decode_timestamp(&args[DETAIL_TIME_OFFSET..DETAIL_TIME_OFFSET + 6])?;
    let value = u16::from_be_bytes([args[DETAIL_VALUE_OFFSET], args[DETAIL_VALUE_OFFSET + 1]]);
    if value == 0 {
        return None;
    }
    Some(Reading {
        // 序号在各槽位内独立递增，拼接槽位字节避免与将来的血糖序号冲突
        measurement_id: format!("{}-{}", SLOT_URIC_ACID[1], seq),
        metric: Metric::UricAcid,
        measured_at_ms: Some(measured_at_ms),
        // 存储单位为 µmol/L，详情响应读数已按该单位编码
        value_scaled: i64::from(value),
        original_value: value.to_string(),
        original_unit: "µmol/L".to_owned(),
    })
}

/// 同步时序所处阶段。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// 待发送时间握手
    QueryTime,
    /// 已发握手，等设备回报时间
    AwaitDeviceTime,
    /// 待发送校时
    SetClock,
    /// 已发校时，等设备确认
    AwaitClockAck,
    /// 待发送概要请求
    RequestSummary,
    /// 等设备回报概要
    AwaitSummary,
    /// 待发送下一条详情查询
    QueryDetail,
    /// 已发详情查询，等设备回报
    AwaitDetail,
    Finished,
}

pub struct SinocareSession {
    stage: Stage,
    /// 通知字节缓冲，跨 `feed` 调用保留未完成帧
    buffer: Vec<u8>,
    /// 待查询详情的测量序号，概要响应后自最新一条递减
    pending_seq: u32,
}

impl SinocareSession {
    fn new() -> Self {
        Self {
            stage: Stage::QueryTime,
            buffer: Vec::new(),
            pending_seq: 0,
        }
    }
}

impl Session for SinocareSession {
    fn step(&mut self) -> SessionAction {
        match self.stage {
            Stage::QueryTime => {
                self.stage = Stage::AwaitDeviceTime;
                SessionAction::Write(build_frame(CMD_TIME_QUERY, &[0x00, 0x00]))
            }
            Stage::AwaitDeviceTime
            | Stage::AwaitClockAck
            | Stage::AwaitSummary
            | Stage::AwaitDetail => SessionAction::Wait,
            Stage::SetClock => {
                self.stage = Stage::AwaitClockAck;
                SessionAction::Write(build_frame(CMD_TIME_SET, &current_timestamp()))
            }
            Stage::RequestSummary => {
                self.stage = Stage::AwaitSummary;
                SessionAction::Write(build_frame(CMD_HISTORY, &SUMMARY_ARGS))
            }
            Stage::QueryDetail => {
                self.stage = Stage::AwaitDetail;
                SessionAction::Write(build_detail_request(self.pending_seq))
            }
            Stage::Finished => SessionAction::Done,
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Reading>, String> {
        self.buffer.extend_from_slice(bytes);
        let frames = drain(&mut self.buffer)?;
        let mut readings = Vec::new();
        for frame in frames {
            match (self.stage, frame.cmd) {
                (Stage::AwaitDeviceTime, CMD_TIME_QUERY) => self.stage = Stage::SetClock,
                (Stage::AwaitClockAck, CMD_TIME_SET) => self.stage = Stage::RequestSummary,
                (Stage::AwaitSummary, CMD_HISTORY) => match parse_summary(&frame.args)? {
                    Some(seq) if seq > 0 => {
                        self.pending_seq = seq;
                        self.stage = Stage::QueryDetail;
                    }
                    // 设备尚无尿酸测量
                    _ => self.stage = Stage::Finished,
                },
                (Stage::AwaitDetail, CMD_HISTORY) => {
                    match parse_detail(&frame.args, self.pending_seq) {
                        Some(reading) => {
                            readings.push(reading);
                            self.pending_seq -= 1;
                            self.stage = if self.pending_seq == 0 {
                                Stage::Finished
                            } else {
                                Stage::QueryDetail
                            };
                        }
                        // 无效详情视为设备中已无更早记录，保留已取得的读数
                        None => self.stage = Stage::Finished,
                    }
                }
                // 未识别命令与乱序帧不推进时序，留待后续补充语义
                _ => {}
            }
        }
        Ok(readings)
    }
}

pub struct SinocareSn;

fn matches_advertisement(mut data: &[u8]) -> bool {
    let mut has_service = false;
    let mut has_company = false;
    while let Some((&length, remainder)) = data.split_first() {
        if length == 0 {
            break;
        }
        let Some((field, tail)) = remainder.split_at_checked(usize::from(length)) else {
            return false;
        };
        let kind = field[0];
        let value = &field[1..];
        match kind {
            0x02 | 0x03 if value.len().is_multiple_of(2) => {
                has_service |= value
                    .chunks_exact(2)
                    .any(|uuid| uuid == SERVICE_UUID.to_le_bytes());
            }
            0xff => has_company |= value.starts_with(&ADVERTISED_COMPANY_ID.to_le_bytes()),
            _ => {}
        }
        data = tail;
    }
    has_service && has_company
}

impl Protocol for SinocareSn {
    fn device_type(&self) -> DeviceType {
        DeviceType::SinocareSn
    }

    fn matches(&self, advertised_name: Option<&str>, data: &[u8]) -> bool {
        if !data.is_empty() {
            return matches_advertisement(data);
        }
        // 兼容单独按名称查询协议的调用方。扫描仅提供原始广播数据。
        let Some(advertised_name) = advertised_name else {
            return false;
        };
        let lower = advertised_name.to_lowercase();
        ["ea-19", "ea19", "sinocare", "sannuo"]
            .iter()
            .any(|token| lower.contains(token))
    }

    fn stable_id(&self, device_id: &str, advertised_name: Option<&str>, _data: &[u8]) -> String {
        // EA-19 的广播名即设备序列号（`SN-` 前缀），不随蓝牙地址轮换；
        // 设备使用可解析随机地址（RPA），绑定时记录的地址会过期，
        // 因此以序列号为稳定身份，广播名缺失时退回地址。
        match advertised_name {
            Some(name) if name.starts_with(SERIAL_NAME_PREFIX) => name.to_owned(),
            _ => device_id.to_owned(),
        }
    }

    fn transport(&self) -> DeviceTransport {
        DeviceTransport {
            service_uuid: format!("{SERVICE_UUID:04X}"),
            characteristic_uuid: CHARACTERISTIC_UUID.to_owned(),
            mtu: MTU,
        }
    }

    fn start_session(&self) -> Box<dyn Session> {
        Box::new(SinocareSession::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::device::device_transport;

    #[test]
    fn 广播同时包含服务和厂商标识时识别设备() {
        let service = [3, 0x03, 0xb0, 0xff];
        let company = [9, 0xff, 0x04, 0x05, 1, 2, 3, 4, 5, 6];
        assert!(!SinocareSn.matches(None, &service));
        assert!(!SinocareSn.matches(None, &company));
        let both = [service.as_slice(), company.as_slice()].concat();
        assert!(SinocareSn.matches(None, &both));
        assert!(!SinocareSn.matches(None, &both[..both.len() - 1]));
        assert!(!SinocareSn.matches(Some("EA-19"), &service));
    }

    #[test]
    fn 稳定身份取广播序列号且地址轮换不影响() {
        // 广播名即序列号：同一设备换了随机地址后身份不变
        assert_eq!(
            SinocareSn.stable_id("46:E6:B4:CC:20:D5", Some("SN-6XP5MS01565"), &[]),
            "SN-6XP5MS01565"
        );
        assert_eq!(
            SinocareSn.stable_id("52:11:22:33:44:55", Some("SN-6XP5MS01565"), &[]),
            "SN-6XP5MS01565"
        );
        // 广播名缺失或不是序列号时退回蓝牙地址
        assert_eq!(
            SinocareSn.stable_id("46:E6:B4:CC:20:D5", None, &[]),
            "46:E6:B4:CC:20:D5"
        );
        assert_eq!(
            SinocareSn.stable_id("46:E6:B4:CC:20:D5", Some("EA-19"), &[]),
            "46:E6:B4:CC:20:D5"
        );
    }

    /// 2026-12-02 抓包原始帧，用于锁定帧格式与校验和规则不发生回归。
    const CAPTURED: &[&[u8]] = &[
        // 手机 → 设备：时间握手请求
        &[0x53, 0x4e, 0x06, 0x20, 0x00, 0x0c, 0x00, 0x00, 0x32],
        // 设备 → 手机：时间握手响应，2026-12-02 12:28:18
        &[
            0x53, 0x4e, 0x0a, 0x20, 0x00, 0x0c, 0x1a, 0x0c, 0x02, 0x0c, 0x1c, 0x12, 0x98,
        ],
        // 手机 → 设备：校时
        &[
            0x53, 0x4e, 0x0a, 0x20, 0x00, 0x06, 0x1a, 0x0c, 0x02, 0x0c, 0x1c, 0x14, 0x94,
        ],
        // 手机 → 设备：概要请求
        &[
            0x53, 0x4e, 0x08, 0x20, 0x00, 0x05, 0x01, 0x00, 0x00, 0x00, 0x2e,
        ],
        // 设备 → 手机：校时确认
        &[
            0x53, 0x4e, 0x0c, 0x20, 0x00, 0x06, 0x1a, 0x0c, 0x02, 0x0c, 0x1c, 0x14, 0x00, 0x01,
            0x97,
        ],
    ];

    /// 2026-12-03 抓包帧：概要响应，血糖与尿酸槽位各一条，尿酸计数 54。
    const SUMMARY_FRAME: &[u8] = &[
        0x53, 0x4e, 0x14, 0x20, 0x02, 0x05, 0x01, 0x02, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x1d,
        0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x36, 0x9c,
    ];
    /// 2026-12-03 抓包帧：手机 → 设备，详情查询尿酸槽位序号 54。
    const DETAIL_REQUEST: &[u8] = &[
        0x53, 0x4e, 0x0c, 0x20, 0x00, 0x05, 0x02, 0x00, 0x01, 0x00, 0x00, 0x36, 0x00, 0x00, 0x6a,
    ];
    /// 2026-12-03 抓包帧：设备 → 手机，序号 54 的详情响应，
    /// 2026-12-03 10:42:10，尿酸 278 µmol/L，已与小程序显示值核对。
    const DETAIL_RESPONSE: &[u8] = &[
        0x53, 0x4e, 0x1c, 0x20, 0x02, 0x05, 0x02, 0x00, 0x36, 0x1a, 0x0c, 0x03, 0x0a, 0x2a, 0x0a,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x01, 0x16, 0x00, 0x02, 0xf0, 0x28, 0x02, 0x0d,
        0x24,
    ];

    /// 改写抓包帧字节并重算校验和。
    fn recalculate(mut frame: Vec<u8>) -> Vec<u8> {
        let sum: u32 = frame[2..frame.len() - 1]
            .iter()
            .map(|byte| u32::from(*byte))
            .sum();
        let last = frame.len() - 1;
        frame[last] = (sum & 0xff) as u8;
        frame
    }

    #[test]
    fn 抓包帧校验和全部成立() {
        let frames: &[&[u8]] = &[
            CAPTURED[0],
            CAPTURED[1],
            CAPTURED[2],
            CAPTURED[3],
            CAPTURED[4],
            SUMMARY_FRAME,
            DETAIL_REQUEST,
            DETAIL_RESPONSE,
        ];
        for frame in frames {
            let mut buffer = frame.to_vec();
            let frames = drain(&mut buffer).expect("抓包帧应可解析");
            assert_eq!(frames.len(), 1);
            assert!(buffer.is_empty(), "整帧应被消耗");
        }
    }

    #[test]
    fn 构造的指令帧与抓包一致() {
        assert_eq!(
            build_frame(CMD_TIME_QUERY, &[0x00, 0x00]),
            CAPTURED[0].to_vec()
        );
        assert_eq!(
            build_frame(CMD_HISTORY, &SUMMARY_ARGS),
            CAPTURED[3].to_vec()
        );
        assert_eq!(build_detail_request(54), DETAIL_REQUEST.to_vec());
    }

    #[test]
    fn 校验和不符时报错() {
        let mut buffer = CAPTURED[0].to_vec();
        let last = buffer.len() - 1;
        buffer[last] ^= 0xff;
        assert!(drain(&mut buffer).is_err());
    }

    #[test]
    fn 分片到达仍能拼出完整帧() {
        let frame = CAPTURED[1].to_vec();
        let mut session = SinocareSession::new();
        session.step(); // 发出手写，转入等设备回报时间
        assert_eq!(session.stage, Stage::AwaitDeviceTime);
        // 前半段不足一帧，不应推进时序
        assert!(session.feed(&frame[..5]).unwrap().is_empty());
        assert_eq!(session.stage, Stage::AwaitDeviceTime);
        assert!(session.feed(&frame[5..]).unwrap().is_empty());
        assert_eq!(session.stage, Stage::SetClock);
    }

    #[test]
    fn 两帧粘连时分别解析() {
        let mut buffer = CAPTURED[0].to_vec();
        buffer.extend_from_slice(CAPTURED[3]);
        let frames = drain(&mut buffer).expect("粘连帧应可解析");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].cmd, CMD_TIME_QUERY);
        assert_eq!(frames[1].cmd, CMD_HISTORY);
        assert!(buffer.is_empty());
    }

    #[test]
    fn 概要响应提取尿酸序号且不产出读数() {
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitSummary;
        let readings = session.feed(SUMMARY_FRAME).expect("概要帧应可解析");
        assert!(readings.is_empty(), "概要响应不含读数");
        assert_eq!(session.pending_seq, 54);
        assert_eq!(session.stage, Stage::QueryDetail);
        // 下一步发出序号 54 的详情查询，与抓包帧逐字节一致
        assert_eq!(
            session.step(),
            SessionAction::Write(DETAIL_REQUEST.to_vec())
        );
    }

    #[test]
    fn 详情响应解码出时刻与尿酸读数() {
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitDetail;
        session.pending_seq = 54;
        let readings = session.feed(DETAIL_RESPONSE).expect("详情帧应可解析");
        assert_eq!(readings.len(), 1);
        let reading = &readings[0];
        assert_eq!(reading.metric, Metric::UricAcid);
        assert_eq!(reading.measurement_id, "1-54");
        assert_eq!(reading.original_value, "278");
        assert_eq!(reading.original_unit, "µmol/L");
        assert_eq!(reading.value_scaled, 278);
        let expected = Local
            .with_ymd_and_hms(2026, 12, 3, 10, 42, 10)
            .single()
            .expect("样本时刻应有效");
        assert_eq!(reading.measured_at_ms, Some(expected.timestamp_millis()));
        // 有效响应后递减序号，继续回溯更早的测量
        assert_eq!(session.pending_seq, 53);
        assert_eq!(session.stage, Stage::QueryDetail);
    }

    #[test]
    fn 无效详情响应终止时序并保留已有读数() {
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitDetail;
        session.pending_seq = 54;
        assert_eq!(session.feed(DETAIL_RESPONSE).unwrap().len(), 1);
        session.step(); // 发出序号 53 的详情查询
        assert_eq!(session.stage, Stage::AwaitDetail);
        // 设备对已无记录的序号回报时刻全零的响应
        let mut exhausted = DETAIL_RESPONSE.to_vec();
        exhausted[9..15].copy_from_slice(&[0u8; 6]);
        let exhausted = recalculate(exhausted);
        assert!(session.feed(&exhausted).unwrap().is_empty());
        assert_eq!(session.stage, Stage::Finished);
        assert_eq!(session.step(), SessionAction::Done);
    }

    #[test]
    fn 详情响应读数为零时终止() {
        let mut frame = DETAIL_RESPONSE.to_vec();
        frame[6 + DETAIL_VALUE_OFFSET] = 0;
        frame[6 + DETAIL_VALUE_OFFSET + 1] = 0;
        let frame = recalculate(frame);
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitDetail;
        session.pending_seq = 54;
        assert!(session.feed(&frame).unwrap().is_empty());
        assert_eq!(session.stage, Stage::Finished);
    }

    #[test]
    fn 概要无尿酸槽位时结束时序() {
        // 只保留血糖槽位记录：LEN 收窄，条数改为 1
        let mut frame = SUMMARY_FRAME[..8].to_vec();
        frame[2] = 0x0d;
        frame[7] = 0x01;
        frame.extend_from_slice(&SUMMARY_FRAME[8..15]);
        frame.push(0);
        let frame = recalculate(frame);
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitSummary;
        assert!(session.feed(&frame).unwrap().is_empty());
        assert_eq!(session.stage, Stage::Finished);
    }

    #[test]
    fn 完整时序按抓包顺序推进() {
        let mut session = SinocareSession::new();
        // 握手请求与抓包帧逐字节一致
        assert_eq!(session.step(), SessionAction::Write(CAPTURED[0].to_vec()));
        assert_eq!(session.step(), SessionAction::Wait);
        // 设备回报时间后转入校时；校时帧含当前时间，只验证命令与长度
        session.feed(CAPTURED[1]).unwrap();
        match session.step() {
            SessionAction::Write(bytes) => {
                assert_eq!(bytes[5], CMD_TIME_SET);
                assert_eq!(bytes[2], 0x0a);
            }
            other => panic!("应发出校时帧，实际 {other:?}"),
        }
        assert_eq!(session.step(), SessionAction::Wait);
        // 设备确认校时后请求概要，与抓包帧一致
        session.feed(CAPTURED[4]).unwrap();
        assert_eq!(session.step(), SessionAction::Write(CAPTURED[3].to_vec()));
        assert_eq!(session.step(), SessionAction::Wait);
        // 概要响应给出尿酸序号，从最新一条开始逐条查询详情
        session.feed(SUMMARY_FRAME).unwrap();
        assert_eq!(
            session.step(),
            SessionAction::Write(DETAIL_REQUEST.to_vec())
        );
        assert_eq!(session.step(), SessionAction::Wait);
        assert_eq!(session.feed(DETAIL_RESPONSE).unwrap().len(), 1);
        // 设备对更早的序号回报无效响应后，按读完收尾
        let mut exhausted = DETAIL_RESPONSE.to_vec();
        exhausted[9..15].copy_from_slice(&[0u8; 6]);
        let exhausted = recalculate(exhausted);
        assert_eq!(
            session.step(),
            SessionAction::Write(build_detail_request(53))
        );
        assert!(session.feed(&exhausted).unwrap().is_empty());
        assert_eq!(session.step(), SessionAction::Done);
    }

    #[test]
    fn 概要响应声明条数超出实到字节时报错() {
        // 记录数字节改为 0x03，但实际仍只有 2 条记录的字节
        let mut frame = SUMMARY_FRAME.to_vec();
        frame[7] = 0x03;
        let frame = recalculate(frame);
        let mut session = SinocareSession::new();
        session.stage = Stage::AwaitSummary;
        assert!(session.feed(&frame).is_err());
    }

    #[test]
    fn 协商的传输参数足以整帧送达最大响应() {
        // ATT 载荷为 MTU - 1，抓包中最大的响应帧须一次送达而不被分片
        assert!(SUMMARY_FRAME.len() <= (MTU - 1) as usize);
        assert!(DETAIL_RESPONSE.len() <= (MTU - 1) as usize);
    }

    #[test]
    fn 按设备类型键取到传输参数() {
        let transport = device_transport("sinocare_sn").expect("已注册类型应有传输参数");
        assert_eq!(transport, SinocareSn.transport());
        assert!(device_transport("未注册类型").is_none());
    }
}
