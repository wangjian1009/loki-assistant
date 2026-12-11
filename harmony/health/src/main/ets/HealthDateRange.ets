import { dayLabel } from './HealthSteps'

/** 详情周期类型 */
export enum PeriodKind {
  Day,
  Week,
  Month,
  HalfYear,
  Year
}

/** 区间起止，含首尾两天 */
export interface DateRange {
  from: string
  to: string
}

export const DAY_MS = 86400000

export function dateMs(date: string): number {
  return Date.parse(date + 'T00:00:00Z')
}

function msDate(ms: number): string {
  return new Date(ms).toISOString().slice(0, 10)
}

export function addDays(date: string, days: number): string {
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
export function monthFirst(date: string, months: number): string {
  const total = Number(date.slice(0, 4)) * 12 + Number(date.slice(5, 7)) - 1 + months
  const year = Math.floor(total / 12)
  const month = total % 12 + 1
  return year.toString().padStart(4, '0') + '-' + month.toString().padStart(2, '0') + '-01'
}

/** 日期所在周的周一 */
export function mondayOf(date: string): string {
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

/** 依据所选日期计算自然日、周、月、半年或年的闭区间。 */
export function periodRange(kind: PeriodKind, anchor: string): DateRange {
  if (kind === PeriodKind.Day) { return { from: anchor, to: anchor } }
  if (kind === PeriodKind.Week) { return weekRange(anchor) }
  if (kind === PeriodKind.Month) { return monthRange(anchor) }
  const half = kind === PeriodKind.HalfYear
  const month = half && Number(anchor.slice(5, 7)) > 6 ? '07' : '01'
  const from = anchor.slice(0, 5) + month + '-01'
  return { from, to: addDays(monthFirst(from, half ? 6 : 12), -1) }
}

/** 月份文案以该月任意一天为准。 */
export function monthLabel(date: string): string {
  return date.slice(0, 4) + '年' + Number(date.slice(5, 7)).toString() + '月'
}

function weekdayLabel(date: string): string {
  const weekdays = ['周日', '周一', '周二', '周三', '周四', '周五', '周六']
  return weekdays[new Date(dateMs(date)).getUTCDay()]
}

export function rangeLabel(kind: PeriodKind, range: DateRange): string {
  const year = range.from.slice(0, 4) + '年'
  if (kind === PeriodKind.Day) { return year + dayLabel(range.from) + ' ' + weekdayLabel(range.from) }
  if (kind === PeriodKind.Month) { return monthLabel(range.from) }
  if (kind === PeriodKind.HalfYear) { return year + (range.from.slice(5, 7) === '01' ? '上半年' : '下半年') }
  if (kind === PeriodKind.Year) { return year }
  const endYear = range.to.slice(0, 4) === range.from.slice(0, 4) ? '' : range.to.slice(0, 4) + '年'
  return year + dayLabel(range.from) + ' – ' + endYear + dayLabel(range.to)
}
