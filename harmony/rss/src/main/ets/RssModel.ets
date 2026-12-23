/**
 * RSS 展示的纯逻辑：日期分组与时间格式化。
 * 不持有网络与状态订阅，便于 Node harness 直接加载测试。
 */
import { RssRow } from 'liblokiworkspace.so'

export interface RssListItem {
  dayHeader: string
  entry: RssRow
}

function dayLabel(date: Date, now: Date): string {
  const sameDay = (a: Date, b: Date): boolean =>
    a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate()
  if (sameDay(date, now)) {
    return '今天'
  }
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1)
  if (sameDay(date, yesterday)) {
    return '昨天'
  }
  return `${date.getFullYear()}年${date.getMonth() + 1}月${date.getDate()}日`
}

/** 按服务端顺序给每天的首篇加日期。逐条渲染，避免同日翻页时复用旧分组。 */
export function listItems(entries: RssRow[]): RssListItem[] {
  const now = new Date()
  const items: RssListItem[] = []
  let previous = ''
  for (const entry of entries) {
    const label = dayLabel(new Date(entry.date * 1000), now)
    items.push({ dayHeader: label === previous ? '' : label, entry: entry })
    previous = label
  }
  return items
}

const pad2 = (value: number): string => (value < 10 ? `0${value}` : `${value}`)

export function formatTime(dateSeconds: number): string {
  const date = new Date(dateSeconds * 1000)
  return `${pad2(date.getHours())}:${pad2(date.getMinutes())}`
}

export function formatFullDate(dateSeconds: number): string {
  const date = new Date(dateSeconds * 1000)
  const weekdays = ['日', '一', '二', '三', '四', '五', '六']
  return `${date.getFullYear()}年${date.getMonth() + 1}月${date.getDate()}日 星期${weekdays[date.getDay()]}  ${formatTime(dateSeconds)}`
}
