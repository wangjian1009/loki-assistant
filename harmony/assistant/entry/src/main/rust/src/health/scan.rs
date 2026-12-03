use std::collections::HashMap;

use super::{
    device::DeviceType,
    protocol::{detect_advertisement, lookup},
};

/// 平台 BLE 扫描回调收到的一条广播。
pub struct BleAdvertisement {
    pub device_id: String,
    pub name: Option<String>,
    pub rssi: i32,
    pub data: Vec<u8>,
}

/// 本轮扫描发现的设备，设备类型为空表示尚未匹配到已注册协议。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub name: Option<String>,
    pub rssi: i32,
    pub device_type: Option<DeviceType>,
    /// 协议定义的设备稳定身份，尚未匹配到协议时为空。
    pub stable_id: Option<String>,
}

/// 一轮扫描的设备列表，由发起平台扫描的调用方独占。
#[derive(Default)]
pub struct DeviceScan {
    indices: HashMap<String, usize>,
    devices: Vec<DiscoveredDevice>,
}

impl DeviceScan {
    pub fn new() -> Self {
        Self::default()
    }

    /// 合并本批广播，按首次发现顺序返回本轮扫描的设备列表。
    pub fn ingest(&mut self, batch: Vec<BleAdvertisement>) -> Vec<DiscoveredDevice> {
        for BleAdvertisement {
            device_id,
            name,
            rssi,
            data,
        } in batch
        {
            let index = self.indices.entry(device_id.clone()).or_insert_with(|| {
                let index = self.devices.len();
                self.devices.push(DiscoveredDevice {
                    device_id,
                    name: None,
                    rssi,
                    device_type: None,
                    stable_id: None,
                });
                index
            });
            let device = &mut self.devices[*index];
            if let Some(name) = name.filter(|name| !name.is_empty()) {
                device.name = Some(name);
            }
            device.rssi = rssi;

            // 广播可能轮换载荷，保留本轮已经匹配到的协议。
            if let Some(protocol) = detect_advertisement(None, &data) {
                device.device_type = Some(protocol.device_type());
            }
            // 广播名可能晚于载荷到达，身份随每次合并重算。
            if let Some(protocol) = device.device_type.and_then(lookup) {
                device.stable_id =
                    Some(protocol.stable_id(&device.device_id, device.name.as_deref(), &data));
            }
        }
        self.devices.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const METER_ADVERTISEMENT: &[u8] = &[3, 0x03, 0xb0, 0xff, 3, 0xff, 0x04, 0x05];

    fn advertisement(
        device_id: &str,
        name: Option<&str>,
        rssi: i32,
        data: &[u8],
    ) -> BleAdvertisement {
        BleAdvertisement {
            device_id: device_id.to_owned(),
            name: name.map(str::to_owned),
            rssi,
            data: data.to_vec(),
        }
    }

    #[test]
    fn scan_merges_batches_and_recognizes_a_late_advertisement() {
        let mut scan = DeviceScan::new();
        let first = scan.ingest(vec![
            advertisement("meter", None, -70, &[]),
            advertisement("scale", Some("EA-19"), -42, &[]),
        ]);
        assert_eq!(first[0].name, None);
        assert_eq!(first[0].device_type, None);

        let second = scan.ingest(vec![
            advertisement("scale", Some("Scale"), -40, &[]),
            advertisement("meter", None, -61, METER_ADVERTISEMENT),
            advertisement("meter", Some("SN-6XP5M"), -60, &[]),
            advertisement("meter", Some(""), -60, &[]),
        ]);
        assert_eq!(
            second,
            vec![
                DiscoveredDevice {
                    device_id: "meter".to_owned(),
                    name: Some("SN-6XP5M".to_owned()),
                    rssi: -60,
                    device_type: Some(DeviceType::SinocareSn),
                    // 广播名晚到：身份随名称合并后重算为序列号
                    stable_id: Some("SN-6XP5M".to_owned()),
                },
                DiscoveredDevice {
                    device_id: "scale".to_owned(),
                    name: Some("Scale".to_owned()),
                    rssi: -40,
                    device_type: None,
                    stable_id: None,
                },
            ]
        );
    }

    #[test]
    fn scan_keeps_rounds_independent() {
        let mut scan = DeviceScan::new();
        let found = scan.ingest(vec![advertisement("meter", None, -70, METER_ADVERTISEMENT)]);
        assert_eq!(found[0].device_type, Some(DeviceType::SinocareSn));
        // 广播名缺失时身份退回蓝牙地址
        assert_eq!(found[0].stable_id.as_deref(), Some("meter"));

        let mut other_scan = DeviceScan::new();
        assert!(other_scan.ingest(vec![]).is_empty());
        let found = other_scan.ingest(vec![advertisement("meter", Some("EA-19"), -70, &[])]);
        assert_eq!(found[0].device_type, None);
        assert_eq!(found[0].stable_id, None);
        assert_eq!(scan.ingest(vec![])[0].name, None);
    }
}
