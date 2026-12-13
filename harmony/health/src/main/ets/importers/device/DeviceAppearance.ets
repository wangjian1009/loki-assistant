/**
 * 设备类型的平台资源登记：图标与显示名按 Rust 给出的设备类型键映射。
 *
 * 显示名走 string 资源配置（`resources/base/element/string.json`），便于按语言
 * 覆盖；新增设备类型时随协议一并登记图标与显示名。
 */

import { common } from '@kit.AbilityKit'

export const PILLBOX_DEVICE_TYPE: string = 'hipee_pb1'

/** 设备类型图标，未登记类型无图标。 */
export function deviceTypeIcon(deviceType: string): Resource | null {
  if (deviceType === 'sinocare_sn') { return $r('app.media.device_sinocare_sn') }
  return null
}

/** 设备类型显示名资源，未登记类型无显示名。 */
export function deviceTypeName(deviceType: string): Resource | null {
  if (deviceType === 'sinocare_sn') { return $r('app.string.device_sinocare_sn_name') }
  return null
}

/** 显示名资源转字符串，供状态提示与无障碍文本等拼接场景。 */
export function deviceTypeNameText(context: common.Context | undefined,
  deviceType: string | undefined | null): string | null {
  if (context === undefined || deviceType === undefined || deviceType === null) { return null }
  const name = deviceTypeName(deviceType)
  return name === null ? null : context.resourceManager.getStringSync(name)
}
