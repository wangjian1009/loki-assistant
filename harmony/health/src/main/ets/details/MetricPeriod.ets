/**
 * 指标详情默认插件的区间、列聚合与统计。
 *
 * 日期一律用 YYYY-MM-DD 字符串，日历运算按 UTC 零点约定固定时区，与
 * HealthSteps 的做法一致；「今天」由调用方传入本地日历日期，便于测试。
 */
import { Metric, MetricRecord } from 'liblokiworkspace.so'
import { dayLabel } from '../HealthSteps'
import { MetricStatus, metricStatus } from './MetricMeta'

/** 详情周期类型 */
export enum PeriodKind {
  Week,
  Month,
  Quarter,
  Custom
}

/** 区间起止，含首尾两天 */
export interface DateRange {
  from: string
  to: string
}

/** 图表列：同列多条记录取平均，状态按平均值判定 */
export interface ChartColumn {
  /** 列起始日期；日列为当日，周列为该周周一 */
  key: string
  label: string
  value: number | null
  status?: MetricStatus
}

/** 区间统计：平均与极值取记录，达标率取正常记录占比，测量天数按日历 */
export interface PeriodStats {
  average: number | null
  max: number | null
  min: number | null
  /** 正常记录数 ÷ 总记录数；Meta 无阈值或无记录时为 null */
  normalRate: number | null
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

const DAY_MS = 86400000

function dateMs(date: string): number {
  return Date.parse(date + 'T00:00:00Z')
}

function msDate(ms: number): string {
  return new Date(ms).toISOString().slice(0, 10)
}

function addDays(date: string, days: number): string {
  return msDate(dateMs(date) + days * DAY_MS)
}

/** 本地 Date 格式化为 YYYY-MM-DD，供日期选择器回填 */
export function localDate(date: Date): string {
  return date.getFullYear().toString() + '-' + (date.getMonth() + 1).toString().padStart(2, '0') + '-' +
    date.getDate().toString().padStart(2, '0')
}

/** 本地今天 */
export function todayString(): string {
  return localDate(new Date())
}

/** 日期所在月平移 months 个月后的首日 */
function monthFirst(date: string, months: number): string {
  const total = Number(date.slice(0, 4)) * 12 + Number(date.slice(5, 7)) - 1 + months
  const year = Math.floor(total / 12)
  const month = total % 12 + 1
  return year.toString().padStart(4, '0') + '-' + month.toString().padStart(2, '0') + '-01'
}

/** 日期所在周的周一 */
function mondayOf(date: string): string {
  const weekday = new Date(date + 'T00:00:00Z').getUTCDay()
  return addDays(date, weekday === 0 ? -6 : 1 - weekday)
}

/** 周区间：周一到周日 */
function weekRange(anchor: string): DateRange {
  const from = mondayOf(anchor)
  return { from: from, to: addDays(from, 6) }
}

/** 月区间：自然月 */
function monthRange(anchor: string): DateRange {
  const from = monthFirst(anchor, 0)
  return { from: from, to: addDays(monthFirst(from, 1), -1) }
}

/** 季区间：自然季 */
function quarterRange(anchor: string): DateRange {
  const month = Number(anchor.slice(5, 7))
  const from = anchor.slice(0, 5) +
    (Math.floor((month - 1) / 3) * 3 + 1).toString().padStart(2, '0') + '-01'
  return { from: from, to: addDays(monthFirst(from, 3), -1) }
}

/** 按类型与锚点日计算区间；自定义默认最近 30 天，之后由调用方维护起止 */
export function periodRange(kind: PeriodKind, anchor: string): DateRange {
  if (kind === PeriodKind.Week) { return weekRange(anchor) }
  if (kind === PeriodKind.Month) { return monthRange(anchor) }
  if (kind === PeriodKind.Quarter) { return quarterRange(anchor) }
  return { from: addDays(anchor, -29), to: anchor }
}

/** 区间整体平移，delta 为周期数 ±1；自定义无翻页，原样返回 */
export function shiftRange(kind: PeriodKind, range: DateRange, delta: number): DateRange {
  if (kind === PeriodKind.Week) {
    return { from: addDays(range.from, 7 * delta), to: addDays(range.to, 7 * delta) }
  }
  if (kind === PeriodKind.Month) { return monthRange(monthFirst(range.from, delta)) }
  if (kind === PeriodKind.Quarter) { return quarterRange(monthFirst(range.from, delta * 3)) }
  return range
}

/** 月份文案「2026年12月」，入参取该月任意一天 */
export function monthLabel(monthDate: string): string {
  return Number(monthDate.slice(0, 4)).toString() + '年' + Number(monthDate.slice(5, 7)).toString() + '月'
}

/** 区间文案：周与自定义显示起止日期，月显示「2026年12月」，季显示「2026年Q4」 */
export function rangeLabel(kind: PeriodKind, range: DateRange): string {
  if (kind === PeriodKind.Month) { return monthLabel(range.from) }
  if (kind === PeriodKind.Quarter) {
    const quarter = Math.floor((Number(range.from.slice(5, 7)) - 1) / 3) + 1
    return Number(range.from.slice(0, 4)).toString() + '年Q' + quarter.toString()
  }
  return dayLabel(range.from) + ' – ' + dayLabel(range.to)
}

function dayCount(range: DateRange): number {
  return Math.round((dateMs(range.to) - dateMs(range.from)) / DAY_MS) + 1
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

function columnOf(metric: Metric, records: MetricRecord[], key: string, weekly: boolean): ChartColumn {
  const to = weekly ? addDays(key, 6) : key
  const values = records.filter(record => record.date >= key && record.date <= to)
    .map(record => record.value)
  const label = weekly ? dayLabel(key) + '当周' : dayLabel(key)
  if (values.length === 0) { return { key: key, label: label, value: null } }
  let sum = 0
  for (const value of values) { sum += value }
  const average = sum / values.length
  const status = metricStatus(metric, average)
  if (status === undefined) { return { key: key, label: label, value: average } }
  return { key: key, label: label, value: average, status: status }
}

/**
 * 按区间生成图表列。列粒度：周 → 7 日列、月 → 当月日列、季 → 周列、
 * 自定义 → ≤31 天用日列否则周列；周列对齐周一，首末列可不满一周。
 */
export function chartColumns(metric: Metric, records: MetricRecord[], range: DateRange,
  kind: PeriodKind): ChartColumn[] {
  const inRange = records.filter(record => record.date >= range.from && record.date <= range.to)
  const weekly = kind === PeriodKind.Quarter || (kind === PeriodKind.Custom && dayCount(range) > 31)
  const keys: string[] = []
  if (weekly) {
    for (let start = mondayOf(range.from); start <= range.to; start = addDays(start, 7)) {
      keys.push(start)
    }
  } else {
    for (let day = range.from; day <= range.to; day = addDays(day, 1)) {
      keys.push(day)
    }
  }
  const columns: ChartColumn[] = []
  for (const key of keys) {
    columns.push(columnOf(metric, inRange, key, weekly))
  }
  return columns
}

export function periodStats(metric: Metric, records: MetricRecord[], range: DateRange,
  today: string): PeriodStats {
  const inRange = records.filter(record => record.date >= range.from && record.date <= range.to)
  let sum = 0
  let max: number | null = null
  let min: number | null = null
  let normal = 0
  let judged = 0
  const days = new Set<string>()
  for (const record of inRange) {
    sum += record.value
    max = max === null ? record.value : Math.max(max, record.value)
    min = min === null ? record.value : Math.min(min, record.value)
    days.add(record.date)
    const status = metricStatus(metric, record.value)
    if (status !== undefined) {
      judged += 1
      if (status === MetricStatus.Normal) { normal += 1 }
    }
  }
  const elapsedEnd = range.to < today ? range.to : today
  const elapsed = Math.max(0, Math.round((dateMs(elapsedEnd) - dateMs(range.from)) / DAY_MS) + 1)
  return {
    average: inRange.length === 0 ? null : sum / inRange.length,
    max: max,
    min: min,
    normalRate: judged === 0 ? null : normal / judged,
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
