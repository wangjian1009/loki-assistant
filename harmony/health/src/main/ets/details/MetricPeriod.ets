/**
 * 指标详情默认插件的区间、列聚合与统计。
 *
 * 日期一律用 YYYY-MM-DD 字符串，日历运算按 UTC 零点约定固定时区，与
 * HealthSteps 的做法一致；「今天」由调用方传入本地日历日期，便于测试。
 */
import { Metric, MetricRecord } from 'liblokiworkspace.so'
import { dayLabel } from '../HealthSteps'
import { DateRange, PeriodKind, DAY_MS, addDays, dateMs, mondayOf, monthFirst, monthLabel } from '../HealthDateRange'
import { MetricStatus, metricMeta, metricStatus } from './MetricMeta'

/** 图表列：同列多条记录取平均，状态按平均值判定 */
export interface ChartColumn {
  /** 列起始日期；日列为当日，周列为周一，月列为月初 */
  key: string
  label: string
  value: number | null
  status?: MetricStatus
}

export interface MetricDistribution {
  normal: number
  high: number
  low: number
}

/** 区间统计：平均与极值取记录，达标率取正常记录占比，测量天数按日历 */
export interface PeriodStats {
  average: number | null
  max: number | null
  min: number | null
  /** 正常记录数 ÷ 总记录数；Meta 无阈值或无记录时为 null */
  normalRate: number | null
  distribution: MetricDistribution | null
  /** 有记录的天数 */
  recordedDays: number
  /** 已过天数 = min(区间末, 今天) − 区间首 + 1，不小于 0 */
  elapsedDays: number
}

/** 按月分组的记录，组按月份倒序 */
export interface MonthGroup {
  /** YYYY-MM */
  month: string
  label: string
  records: MetricRecord[]
}

/** 散点最高刻度取整，类比 stepScale */
export function columnScale(columns: ChartColumn[]): number {
  let largest = 0
  for (const column of columns) {
    largest = Math.max(largest, column.value ?? 0)
  }
  if (largest === 0) { return 1 }
  const unit = Math.pow(10, Math.floor(Math.log10(largest)))
  return Math.ceil(largest / unit) * unit
}

interface ColumnTotals {
  sum: number
  count: number
}

/** 日、周和月视图按天，半年按周，年按月聚合。 */
export function chartColumns(metric: Metric, records: MetricRecord[], range: DateRange,
  kind: PeriodKind): ChartColumn[] {
  const weekly = kind === PeriodKind.HalfYear
  const monthly = kind === PeriodKind.Year
  const totals = new Map<string, ColumnTotals>()
  for (const record of records) {
    if (record.metric !== metric || record.date < range.from || record.date > range.to) { continue }
    const key = weekly ? mondayOf(record.date) : monthly ? monthFirst(record.date, 0) : record.date
    const previous = totals.get(key)
    totals.set(key, { sum: (previous?.sum ?? 0) + record.value, count: (previous?.count ?? 0) + 1 })
  }
  const columns: ChartColumn[] = []
  let start = weekly ? mondayOf(range.from) : range.from
  while (start <= range.to) {
    const visibleStart = start < range.from ? range.from : start
    const label = monthly ? monthLabel(start) : weekly ? dayLabel(visibleStart) + '当周' : dayLabel(start)
    const total = totals.get(start)
    const average = total === undefined ? null : total.sum / total.count
    const column: ChartColumn = { key: start, label, value: average }
    if (average !== null) { column.status = metricStatus(metric, average) }
    columns.push(column)
    start = monthly ? monthFirst(start, 1) : addDays(start, weekly ? 7 : 1)
  }
  return columns
}

export function periodStats(metric: Metric, records: MetricRecord[], range: DateRange,
  today: string): PeriodStats {
  const inRange = records.filter(record => record.metric === metric && record.date >= range.from && record.date <= range.to)
  let sum = 0
  let max: number | null = null
  let min: number | null = null
  const distribution: MetricDistribution | null =
    metricMeta(metric).thresholds === undefined ? null : { normal: 0, high: 0, low: 0 }
  const days = new Set<string>()
  for (const record of inRange) {
    sum += record.value
    max = max === null ? record.value : Math.max(max, record.value)
    min = min === null ? record.value : Math.min(min, record.value)
    days.add(record.date)
    if (distribution !== null) {
      const status = metricStatus(metric, record.value)
      if (status === MetricStatus.Normal) {
        distribution.normal++
      } else if (status === MetricStatus.High) {
        distribution.high++
      } else if (status === MetricStatus.Low) {
        distribution.low++
      }
    }
  }
  const elapsedEnd = range.to < today ? range.to : today
  const elapsed = Math.max(0, Math.round((dateMs(elapsedEnd) - dateMs(range.from)) / DAY_MS) + 1)
  return {
    average: inRange.length === 0 ? null : sum / inRange.length,
    max: max,
    min: min,
    normalRate: distribution === null || inRange.length === 0 ? null : distribution.normal / inRange.length,
    distribution,
    recordedDays: days.size,
    elapsedDays: elapsed
  }
}

/** 按月分组；入参须已按日期倒序（query 返回序），组内保留原有顺序 */
export function monthGroups(records: MetricRecord[]): MonthGroup[] {
  const groups: MonthGroup[] = []
  for (const record of records) {
    const month = record.date.slice(0, 7)
    const last = groups.length > 0 ? groups[groups.length - 1] : null
    if (last !== null && last.month === month) {
      last.records.push(record)
    } else {
      groups.push({ month: month, label: monthLabel(record.date), records: [record] })
    }
  }
  return groups
}
