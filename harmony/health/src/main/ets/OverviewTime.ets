import { dayLabel } from './HealthSteps'
import { HEALTH_FILL, HEALTH_MUTED } from './HealthTrend'

const DAY_MS: number = 86400000
const TODAY_TEXT: string = '#005BB8'

function daysSince(date: string, today: string): number {
  return (Date.parse(today + 'T00:00:00Z') - Date.parse(date + 'T00:00:00Z')) / DAY_MS
}

export function overviewDateLabel(date: string, today: string, relative: boolean = false): string {
  const days = daysSince(date, today)
  if (days === 0) { return '今天' }
  if (days === 1) { return '昨天' }
  if (days >= 2 && (relative || days <= 6)) { return days.toString() + ' 天前' }
  const year = date.slice(0, 4)
  return (year === today.slice(0, 4) ? '' : year + '年') + dayLabel(date)
}

export function overviewEntryTime(date: string, today: string, time: string): string {
  const label = overviewDateLabel(date, today, true)
  return time && (label === '今天' || label === '昨天') ? label + ' ' + time : label
}

export function overviewClockLabel(date: Date): string {
  return date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
}

@Component
export struct OverviewTime {
  @Prop date: string = ''
  @Prop today: string = ''
  @Prop time: string = ''
  @Prop textSize: number = 11

  build() {
    Row({ space: 4 }) {
      if (this.date === this.today && this.date.length > 0) {
        Text('今天').fontSize(this.textSize).fontWeight(FontWeight.Medium).fontColor(TODAY_TEXT)
          .padding({ left: 4, right: 4, top: 1, bottom: 1 })
          .backgroundColor(HEALTH_FILL).borderRadius(4).maxLines(1)
        if (this.time.length > 0) {
          Text(this.time).fontSize(this.textSize).fontColor(HEALTH_MUTED).maxLines(1)
        }
      } else {
        Text(overviewEntryTime(this.date, this.today, this.time))
          .fontSize(this.textSize).fontColor(HEALTH_MUTED).maxLines(1)
      }
    }.flexShrink(0)
  }
}
