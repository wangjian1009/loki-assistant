/**
 * 指标详情默认插件的展示 Meta 与记录展示文案。
 *
 * 阈值属于页面展示定义，由本文件的 Meta 统一声明，Rust 记录接口不下发阈值；
 * metricName/metricUnit/metricValue/recordTime/sourceName 为首页与详情插件
 * 共用的展示映射，只维护这一份。
 */
import { common } from '@kit.AbilityKit'
import { Metric, MetricRecord, SourceKind } from 'liblokiworkspace.so'
import { dayLabel } from '../HealthSteps'
import { deviceTypeNameText } from '../importers/device/DeviceAppearance'

/** 读数正常区间：低于 low 偏低，高于 high 偏高 */
export interface MetricThresholds {
  low: number
  high: number
}

/** 指标展示 Meta，当前只含阈值 */
export interface MetricMeta {
  thresholds?: MetricThresholds
}

/**
 * 阈值当前取三诺微信小程序的设定：尿酸正常区间 150–350 µmol/L。
 * 小程序自身口径不一致（记录标签与 AI 文案把 300 标「偏高」，而同屏散点颜色
 * 与达标率 67% 按 300 正常、352 偏高计算），取图表与统计的多数口径。
 * 血糖等指标暂无证据来源，Meta 不给阈值（不显示状态标签），有证据再补。
 */
export function metricMeta(metric: Metric): MetricMeta {
  if (metric === Metric.UricAcid) { return { thresholds: { low: 150, high: 350 } } }
  return {}
}

/** 读数相对正常区间的状态 */
export enum MetricStatus {
  Low,
  Normal,
  High
}

/** 按阈值判定读数状态；Meta 无阈值时返回 undefined，界面不显示状态标签 */
export function metricStatus(metric: Metric, value: number): MetricStatus | undefined {
  const thresholds = metricMeta(metric).thresholds
  if (thresholds === undefined) { return undefined }
  if (value < thresholds.low) { return MetricStatus.Low }
  if (value > thresholds.high) { return MetricStatus.High }
  return MetricStatus.Normal
}

export function statusLabel(status: MetricStatus): string {
  if (status === MetricStatus.High) { return '偏高' }
  if (status === MetricStatus.Low) { return '偏低' }
  return '正常'
}

// ── 首页与详情插件共用的展示映射 ────────────────────────────

export function metricName(metric: Metric): string {
  if (metric === Metric.Steps) { return '步数' }
  if (metric === Metric.ActiveEnergy) { return '活动热量' }
  if (metric === Metric.SleepDuration) { return '睡眠时长' }
  if (metric === Metric.BodyWeight) { return '体重' }
  if (metric === Metric.BloodGlucose) { return '血糖' }
  return '尿酸'
}

export function metricUnit(metric: Metric): string {
  if (metric === Metric.Steps) { return '步' }
  if (metric === Metric.ActiveEnergy) { return 'kcal' }
  if (metric === Metric.SleepDuration) { return '分钟' }
  if (metric === Metric.BodyWeight) { return 'kg' }
  if (metric === Metric.BloodGlucose) { return 'mmol/L' }
  return 'µmol/L'
}

/** 体重保留两位小数，血糖保留一位，其余取整 */
export function metricValueText(metric: Metric, value: number): string {
  if (metric === Metric.BodyWeight) { return value.toFixed(2) }
  if (metric === Metric.BloodGlucose) { return value.toFixed(1) }
  return Math.round(value).toLocaleString()
}

export function metricValue(record: MetricRecord): string {
  return metricValueText(record.metric, record.value)
}

/** 当天汇总按日期展示，单次测量显示到分钟 */
export function recordTime(record: MetricRecord): string {
  if (record.source.kind === SourceKind.HuaweiHealth && record.measuredAtMs === undefined) {
    return dayLabel(record.date)
  }
  const date = new Date(record.measuredAtMs ?? record.receivedAtMs)
  return (date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
    date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
}

/** 来源显示名；context 供设备类型显示名查询 string 资源，由调用方注入 */
export function sourceName(context: common.Context | undefined, record: MetricRecord): string {
  if (record.source.deviceType === 'huawei_health') { return '运动健康' }
  if (record.source.kind === SourceKind.HuaweiHealth) { return '华为运动健康' }
  if (record.source.kind === SourceKind.Manual) { return '手动记录' }
  return deviceTypeNameText(context, record.source.deviceType) ?? '测量设备'
}
