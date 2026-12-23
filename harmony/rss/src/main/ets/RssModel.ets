/**
 * RSS 展示的纯逻辑：日期分组、时间与未读判定。
 * 不持有网络与状态订阅，便于 Node harness 直接加载测试。
 */
import { RssEntrySummary } from 'liblokiworkspace.so'

export interface RssDayGroup {
  label: string
  entries: RssEntrySummary[]
}

export function isUnread(entry: RssEntrySummary): boolean {
  return entry.tags.includes('unread')
}

function dayLabel(date: Date, now: Date): string {
  const sameDay = (a: Date, b: Date): boolean =>
    a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate()
  if (sameDay(date, now)) {
    return 'TODAY'
  }
  const yesterday = new Date(now.getTime() - 86400000)
  if (sameDay(date, yesterday)) {
    return 'YESTERDAY'
  }
  return `${date.getFullYear()}年${date.getMonth() + 1}月${date.getDate()}日`
}

/** 条目按本地日期分节，保持服务端的新到旧顺序。 */
export function groupEntriesByDay(entries: RssEntrySummary[]): RssDayGroup[] {
  const now = new Date()
  const groups: RssDayGroup[] = []
  for (const entry of entries) {
    const label = dayLabel(new Date(entry.date * 1000), now)
    let group = groups.find(item => item.label === label)
    if (!group) {
      group = { label: label, entries: [] }
      groups.push(group)
    }
    group.entries.push(entry)
  }
  return groups
}

const pad2 = (value: number): string => (value < 10 ? `0${value}` : `${value}`)

export function formatTime(dateSeconds: number): string {
  const date = new Date(dateSeconds * 1000)
  return `${pad2(date.getHours())}:${pad2(date.getMinutes())}`
}

export function formatFullDate(dateSeconds: number): string {
  const date = new Date(dateSeconds * 1000)
  const weekdays = ['SUNDAY', 'MONDAY', 'TUESDAY', 'WEDNESDAY', 'THURSDAY', 'FRIDAY', 'SATURDAY']
  const months = ['JANUARY', 'FEBRUARY', 'MARCH', 'APRIL', 'MAY', 'JUNE',
    'JULY', 'AUGUST', 'SEPTEMBER', 'OCTOBER', 'NOVEMBER', 'DECEMBER']
  return `${weekdays[date.getDay()]}, ${date.getDate()} ${months[date.getMonth()]} ` +
    `${date.getFullYear()} AT ${pad2(date.getHours())}:${pad2(date.getMinutes())}`
}
