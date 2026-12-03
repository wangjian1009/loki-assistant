//! 测量设备协议接入框架。
//!
//! 协议解析与时序编排属于业务规则，集中在 Rust；ArkTS 只负责 BLE 字节收发。
//! 新增一种设备：实现 [`Protocol`] 与 [`Session`]，在 [`PROTOCOLS`] 注册一行，
//! 传输层与存储层无需改动。

pub mod sinocare_sn;

use super::Metric;
use super::device::DeviceType;

/// 一条已解码的读数。
#[derive(Clone, Debug)]
pub struct Reading {
    /// 设备内该次测量的标识，同一次测量的多个指标共享。
    pub measurement_id: String,
    pub metric: Metric,
    /// 测量时刻（UTC 毫秒）。设备未提供时为 `None`，由存储层按接收时间兜底。
    pub measured_at_ms: Option<i64>,
    /// 归一化整数值，单位由 `Metric::scaled_unit` 定义。
    pub value_scaled: i64,
    /// 原始读数文本。
    pub original_value: String,
    /// 原始单位。
    pub original_unit: String,
}

/// 会话下一步动作，由传输层执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionAction {
    /// 向设备写入这些字节。
    Write(Vec<u8>),
    /// 等待设备通知，收到后调用 [`Session::feed`]。
    Wait,
    /// 时序结束。
    Done,
}

/// 协议的 BLE 传输参数。
///
/// 界面据此在 GATT 枚举结果中定位数据特征值，传输层不持有任何协议常量。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_env = "ohos", napi_derive_ohos::napi(object))]
pub struct DeviceTransport {
    /// GATT 服务 UUID 的 16 位短标识，大写十六进制，如 `FFB0`。
    pub service_uuid: String,
    /// 数据特征值 UUID 的 16 位短标识，收发共用一个特征值。
    pub characteristic_uuid: String,
    /// 需协商的 MTU。默认 ATT 载荷 20 字节装不下单帧历史响应。
    pub mtu: u32,
}

/// 一次「连接 → 拉取历史」的协议时序。
pub trait Session: Send {
    /// 下一步动作。需要当前时刻的协议自行读取本机时钟。
    fn step(&mut self) -> SessionAction;
    /// 喂入设备通知的原始字节，推进时序，返回本次解析出的读数。
    ///
    /// 实现方负责帧缓冲，允许字节分片到达或多帧粘连。
    fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Reading>, String>;
}

/// 一种设备协议。
pub trait Protocol: Send + Sync {
    fn device_type(&self) -> DeviceType;

    /// 依据广播名和原始广播数据判断是否为本协议设备。
    fn matches(&self, advertised_name: Option<&str>, data: &[u8]) -> bool;

    /// 本协议设备的稳定标识。
    ///
    /// 框架不解释该值，只用于合并设备档案与归属读数；标识由协议自行定义，
    /// 蓝牙地址会轮换的设备应从广播中提取不随地址变化的身份（如序列号），
    /// 无法提取时退回蓝牙地址。
    fn stable_id(&self, device_id: &str, advertised_name: Option<&str>, data: &[u8]) -> String;

    /// 该协议的 BLE 传输参数。
    fn transport(&self) -> DeviceTransport;

    /// 建立一次同步会话。
    fn start_session(&self) -> Box<dyn Session>;
}

/// 已注册协议表。新增协议在此登记一行。
static PROTOCOLS: &[&(dyn Protocol + 'static)] = &[&sinocare_sn::SinocareSn];

/// 按设备类型取协议。
pub fn lookup(device_type: DeviceType) -> Option<&'static dyn Protocol> {
    PROTOCOLS
        .iter()
        .find(|protocol| protocol.device_type() == device_type)
        .copied()
}

/// 仅提供广播名时匹配协议。
pub fn detect(advertised_name: &str) -> Option<&'static dyn Protocol> {
    detect_advertisement(Some(advertised_name), &[])
}

/// 从已注册协议中查找匹配的设备协议。
pub(crate) fn detect_advertisement(
    advertised_name: Option<&str>,
    data: &[u8],
) -> Option<&'static dyn Protocol> {
    PROTOCOLS
        .iter()
        .find(|protocol| protocol.matches(advertised_name, data))
        .copied()
}
