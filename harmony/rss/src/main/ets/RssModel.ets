/**
 * RSS 展示的纯逻辑：分组、时间与状态判定。
 * 不持有网络与状态订阅，便于 Node harness 直接加载测试。
 */
import { RssEntrySummary, RssFeed } from 'liblokiworkspace.so'

export interface RssDayGroup {
  label: string
  entries: RssEntrySummary[]
}

export interface RssTagGroup {
  tag: string
  feeds: RssFeed[]
  unread: number
}

export function isUnread(entry: RssEntrySummary): boolean {
  return entry.tags.includes('unread')
}

export function isStarred(entry: RssEntrySummary): boolean {
  return entry.tags.includes('starred')
}

export function feedDisplayName(feed: RssFeed): string {
  const title = feed.title
  return title && title.trim().length > 0 ? title : feed.id
}

/** 订阅按首个标签分组；无标签订阅归入空标签组，由界面放到 FEEDS 区。 */
export function groupFeedsByTag(feeds: RssFeed[]): RssTagGroup[] {
  const groups: RssTagGroup[] = []
  for (const feed of feeds) {
    const tag = feed.tags.length > 0 ? feed.tags[0] : ''
    let group = groups.find(item => item.tag === tag)
    if (!group) {
      group = { tag: tag, feeds: [], unread: 0 }
      groups.push(group)
    }
    group.feeds.push(feed)
    group.unread += feed.unread_count
  }
  return groups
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

/** 订阅页副标题：最近一次同步的本地时刻。 */
export function formatSyncLabel(lastUpdate: number | undefined): string {
  if (lastUpdate === undefined || lastUpdate <= 0) {
    return '尚未同步'
  }
  const date = new Date(lastUpdate * 1000)
  return `Today at ${pad2(date.getHours())}:${pad2(date.getMinutes())}`
}
