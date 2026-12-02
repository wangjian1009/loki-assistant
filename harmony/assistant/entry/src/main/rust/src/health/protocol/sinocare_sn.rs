//! 三诺 SN 协议（帧头 `53 4E`，即 ASCII "SN"）。
//!
//! 帧格式与指令语义来自真机 HCI 抓包逆向，厂商未公开文档。结构如下：
//!
//! ```text
//! 53 4E │ LEN │ 20 XX │ CMD │ ARGS… │ CKS
//! ```
//!
//! `LEN` 自 `20` 字节起算并包含 `CKS`；`CKS` 为 `LEN` 与其后除 `CKS` 外
//! 各字节的累加和低 8 位。抓包所见 6 帧全部符合此规则。
//!
//! 已确认的命令：
//! - `0x0c` 时间握手，请求 ARGS 为 `00 00`，设备回报 6 字节时间戳
//! - `0x06` 校时，ARGS 为 6 字节时间戳
//! - `0x05` 历史读取，请求 ARGS 为 `01 00 00 00`，响应携带记录
//!
//! 时间戳为 `YY MM DD HH MM SS` 各一字节二进制，设备本地时间、不含时区。

use chrono::{Datelike, Local, Timelike};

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

/// 历史请求的固定 ARGS，取自抓包。
const HISTORY_ARGS: [u8; 4] = [0x01, 0x00, 0x00, 0x00];
/// 历史响应中每条记录的字节数。
const RECORD_LEN: usize = 7;

/// 收发数据的 GATT 服务，抓包所见属性为写无响应 + 通知。
const SERVICE_UUID: &str = "FFB0";
/// 服务内承载协议帧的特征值，写入与通知共用。
const CHARACTERISTIC_UUID: &str = "FFB2";
/// 抓包中手机侧协商的 MTU。历史响应单帧 23 字节，超出默认 ATT 载荷。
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

/// 解析历史响应中的记录。
fn parse_history(args: &[u8]) -> Result<Vec<Reading>, String> {
    if args.len() < 2 {
        return Err(format!("历史响应过短：{} 字节", args.len()));
    }
    // ARGS 首字节含义未确认，抓包恒为 0x01；次字节为记录条数
    let count = usize::from(args[1]);
    let body = &args[2..];
    if body.len() < count * RECORD_LEN {
        return Err(format!(
            "历史响应声明 {} 条记录，实到 {} 字节",
            count,
            body.len()
        ));
    }
    Ok((0..count)
        .map(|index| decode_record(&body[index * RECORD_LEN..(index + 1) * RECORD_LEN]))
        .collect())
}

/// 解码一条 7 字节记录。
///
/// 【待验证】字段划分与数值缩放来自单台设备 2 条记录的抓包，尚无第二次采样佐证。
/// 抓包样本为 `00 00 04 00 01 00 1d` 与 `00 01 04 00 01 00 35`：只有字节 1 与字节 6
/// 不同，字节 2–5 两条完全相同（`04 00 01 00`）。设备一次采血同时出血糖与尿酸，
/// 两条记录同属一次测量，故字节 2–5 很可能是共享的测量时刻（按 `DD HH MM SS`
/// 解读为「4 日 00:01:00」，格式合法，但 4 字节装不下年份），字节 1 更可能是
/// 指标类型标识而非记录序号；微信小程序的历史记录显示测量时刻，印证设备侧
/// 存在时间信息，若时刻不在历史响应内则小程序用了抓包未出现的其他命令。
/// 当前暂按序号奇偶归类（偶数血糖、奇数尿酸）、缩放 ×10、时刻留空；
/// 若字节 1 确为类型标识，则归类相反且两条共享同一时刻。
/// 验证方式：小程序打开历史记录页的同时抓 HCI snoop log，用界面时刻对帧内字节。
/// 归类、缩放与时刻提取的改动只需调整本函数。
fn decode_record(record: &[u8]) -> Reading {
    let index = record[1];
    let raw = i64::from(record[6]);
    let measurement_id = index.to_string();
    // 设备侧存在测量时刻（小程序历史记录可见），但历史响应的时刻字段尚未确认，
    // 暂留空交由存储层按接收时间兜底
    let measured_at_ms = None;
    if index % 2 == 0 {
        Reading {
            measurement_id,
            metric: Metric::BloodGlucose,
            measured_at_ms,
            // 存储单位为 0.001 mmol/L，设备读数放大 10 倍，故再乘 100
            value_scaled: raw * 100,
            original_value: format!("{:.1}", raw as f64 / 10.0),
            original_unit: "mmol/L".to_owned(),
        }
    } else {
        Reading {
            measurement_id,
            metric: Metric::UricAcid,
            measured_at_ms,
            // 存储单位为 µmol/L，设备读数缩小 10 倍，故乘 10
            value_scaled: raw * 10,
            original_value: (raw * 10).to_string(),
            original_unit: "µmol/L".to_owned(),
        }
    }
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
    /// 待发送历史请求
    RequestHistory,
    /// 等设备回报历史记录
    AwaitHistory,
    Finished,
}

pub struct SinocareSession {
    stage: Stage,
    /// 通知字节缓冲，跨 `feed` 调用保留未完成帧
    buffer: Vec<u8>,
}

impl SinocareSession {
    fn new() -> Self {
        Self {
            stage: Stage::QueryTime,
            buffer: Vec::new(),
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
            Stage::AwaitDeviceTime | Stage::AwaitClockAck | Stage::AwaitHistory => {
                SessionAction::Wait
            }
            Stage::SetClock => {
                self.stage = Stage::AwaitClockAck;
                SessionAction::Write(build_frame(CMD_TIME_SET, &current_timestamp()))
            }
            Stage::RequestHistory => {
                self.stage = Stage::AwaitHistory;
                SessionAction::Write(build_frame(CMD_HISTORY, &HISTORY_ARGS))
            }
            Stage::Finished => SessionAction::Done,
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Reading>, String> {
        self.buffer.extend_from_slice(bytes);
        let frames = drain(&mut self.buffer)?;
        let mut readings = Vec::new();
        for frame in frames {
            match frame.cmd {
                CMD_TIME_QUERY => self.stage = Stage::SetClock,
                CMD_TIME_SET => self.stage = Stage::RequestHistory,
                CMD_HISTORY => {
                    readings.extend(parse_history(&frame.args)?);
                    self.stage = Stage::Finished;
                }
                // 未识别命令不推进时序，留待后续补充语义
                _ => {}
            }
        }
        Ok(readings)
    }
}

pub struct SinocareSn;

impl Protocol for SinocareSn {
    fn device_type(&self) -> DeviceType {
        DeviceType::SinocareSn
    }

    fn matches(&self, advertised_name: &str) -> bool {
        let lower = advertised_name.to_lowercase();
        ["ea-19", "ea19", "sinocare", "sannuo"]
            .iter()
            .any(|token| lower.contains(token))
    }

    fn transport(&self) -> DeviceTransport {
        DeviceTransport {
            service_uuid: SERVICE_UUID.to_owned(),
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

    /// 抓包原始帧，用于锁定帧格式与校验和规则不发生回归。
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
        // 手机 → 设备：历史请求
        &[
            0x53, 0x4e, 0x08, 0x20, 0x00, 0x05, 0x01, 0x00, 0x00, 0x00, 0x2e,
        ],
        // 设备 → 手机：校时确认
        &[
            0x53, 0x4e, 0x0c, 0x20, 0x00, 0x06, 0x1a, 0x0c, 0x02, 0x0c, 0x1c, 0x14, 0x00, 0x01,
            0x97,
        ],
    ];

    #[test]
    fn 抓包帧校验和全部成立() {
        for frame in CAPTURED {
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
            build_frame(CMD_HISTORY, &HISTORY_ARGS),
            CAPTURED[3].to_vec()
        );
    }

    #[test]
    fn 校验和不符时报错() {
        let mut buffer = CAPTURED[0].to_vec();
        let last = buffer.len() - 1;
        buffer[last] ^= 0xff;
        assert!(drain(&mut buffer).is_err());
    }

    /// 抓包帧 362：LEN=0x14，CMD=0x05，携带 2 条记录。
    const HISTORY_FRAME: &[u8] = &[
        0x53, 0x4e, 0x14, 0x20, 0x02, 0x05, 0x01, 0x02, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x1d,
        0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x35, 0x9b,
    ];

    #[test]
    fn 分片到达仍能拼出完整帧() {
        let frame = CAPTURED[1].to_vec();
        let mut session = SinocareSession::new();
        // 前半段不足一帧，不应推进时序
        assert!(session.feed(&frame[..5]).unwrap().is_empty());
        assert_eq!(session.stage, Stage::QueryTime);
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
    fn 历史响应解析出两条读数() {
        let mut session = SinocareSession::new();
        let readings = session.feed(HISTORY_FRAME).expect("历史帧应可解析");
        assert_eq!(readings.len(), 2);
        // 序号 0 归血糖、序号 1 归尿酸，缩放同为 ×10；此为待验证假设
        assert_eq!(readings[0].metric, Metric::BloodGlucose);
        assert_eq!(readings[0].measurement_id, "0");
        assert_eq!(readings[0].original_value, "2.9");
        assert_eq!(readings[0].original_unit, "mmol/L");
        assert_eq!(readings[0].value_scaled, 2900);
        assert_eq!(readings[1].metric, Metric::UricAcid);
        assert_eq!(readings[1].measurement_id, "1");
        assert_eq!(readings[1].original_value, "530");
        assert_eq!(readings[1].original_unit, "µmol/L");
        assert_eq!(readings[1].value_scaled, 530);
        assert_eq!(session.stage, Stage::Finished);
    }

    #[test]
    fn 历史记录缺少时间戳() {
        let mut session = SinocareSession::new();
        let readings = session.feed(HISTORY_FRAME).unwrap();
        assert!(readings.iter().all(|item| item.measured_at_ms.is_none()));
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
        // 设备确认校时后请求历史，与抓包帧一致
        session.feed(CAPTURED[4]).unwrap();
        assert_eq!(session.step(), SessionAction::Write(CAPTURED[3].to_vec()));
        assert_eq!(session.step(), SessionAction::Wait);
        // 收到记录后时序结束
        session.feed(HISTORY_FRAME).unwrap();
        assert_eq!(session.step(), SessionAction::Done);
    }

    #[test]
    fn 历史响应声明条数超出实到字节时报错() {
        // 记录数字节改为 0x03，但实际仍只有 2 条记录的字节
        let mut frame = HISTORY_FRAME.to_vec();
        frame[7] = 0x03;
        let sum: u32 = frame[2..frame.len() - 1]
            .iter()
            .map(|byte| u32::from(*byte))
            .sum();
        let last = frame.len() - 1;
        frame[last] = (sum & 0xff) as u8;
        let mut session = SinocareSession::new();
        assert!(session.feed(&frame).is_err());
    }

    #[test]
    fn 协商的传输参数足以整帧送达历史响应() {
        // ATT 载荷为 MTU - 1，抓包中最大的历史响应须一次送达而不被分片
        assert!(HISTORY_FRAME.len() <= (MTU - 1) as usize);
    }

    #[test]
    fn 按设备类型键取到传输参数() {
        let transport = device_transport("sinocare_sn").expect("已注册类型应有传输参数");
        assert_eq!(transport, SinocareSn.transport());
        assert!(device_transport("未注册类型").is_none());
    }
}
