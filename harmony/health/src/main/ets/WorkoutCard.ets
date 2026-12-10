import { WorkoutRecord } from 'liblokiworkspace.so'
import { HEALTH_ACCENT, HEALTH_MUTED, HEALTH_TEXT } from './HealthTrend'
import { OverviewTime } from './OverviewTime'

@Component
export struct WorkoutCard {
  @Prop record: WorkoutRecord
  @Prop expanded: boolean = false
  @Prop today: string = ''

  private summary(): string {
    return [this.record.duration, this.record.distance, this.record.energy]
      .filter(value => value !== undefined && value.length > 0)
      .join(' · ')
  }

  private heartRate(): string {
    const labels: string[] = []
    if (this.record.averageHeartRate) { labels.push('平均心率 ' + this.record.averageHeartRate) }
    if (this.record.maxHeartRate) { labels.push('最高心率 ' + this.record.maxHeartRate) }
    return labels.join(' · ')
  }

  build() {
    Row({ space: 10 }) {
      Stack() {
        SymbolGlyph($r('sys.symbol.steps')).fontSize(18).fontColor([Color.White]).accessibilityLevel('no')
      }.width(34).height(34).borderRadius(10).backgroundColor(HEALTH_ACCENT)
      Column({ space: 4 }) {
        Text(this.record.activity).fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        if (this.today.length > 0) {
          Row({ space: 4 }) {
            OverviewTime({ date: this.record.date, today: this.today, time: this.record.startTime.slice(0, 5) })
            Text('· ' + this.record.sourceName).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
              .textOverflow({ overflow: TextOverflow.Ellipsis })
          }
        } else {
          Text(this.record.date + ' ' + this.record.startTime + ' · ' + this.record.sourceName)
            .fontSize(11).fontColor(HEALTH_MUTED)
        }
        Text(this.summary()).fontSize(13).fontColor(HEALTH_TEXT)
        if (this.expanded) {
          Text('结束 ' + this.record.endTime).fontSize(12).fontColor(HEALTH_MUTED)
          if (this.heartRate().length > 0) {
            Text(this.heartRate()).fontSize(12).fontColor(HEALTH_MUTED)
          }
        }
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      if (!this.expanded) {
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_MUTED])
          .accessibilityLevel('no')
      }
    }.width('100%').padding(12).alignItems(VerticalAlign.Top)
  }
}
