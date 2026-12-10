import { WorkoutRecord } from 'liblokiworkspace.so'
import { HEALTH_MUTED, HEALTH_TEXT } from './HealthTrend'
import { dayLabel } from './HealthSteps'
import { OverviewTime } from './OverviewTime'
import { WorkoutIcon } from './WorkoutIcon'
import { DETAIL } from './details/HealthDetailStyle'
import { workoutDistance, workoutDurationLabel, workoutEnergy, workoutSeconds } from './details/WorkoutHistoryData'

const HISTORY_SECONDARY: string = '#64646B'

@Component
export struct WorkoutCard {
  @Prop record: WorkoutRecord
  @Prop today: string = ''

  private summary(): string {
    return [workoutDurationLabel(this.record.duration), this.record.distance, this.record.energy]
      .filter(value => value !== undefined && value.length > 0)
      .join(' · ')
  }

  build() {
    Row({ space: 10 }) {
      WorkoutIcon({ activity: this.record.activity, diameter: 34 })
      Column({ space: 4 }) {
        Text(this.record.activity).fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        Row({ space: 4 }) {
          OverviewTime({ date: this.record.date, today: this.today, time: this.record.startTime.slice(0, 5) })
          Text('· ' + this.record.sourceName).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
        }
        Text(this.summary()).fontSize(13).fontColor(HEALTH_TEXT)
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_MUTED])
        .accessibilityLevel('no')
    }.width('100%').padding(12).alignItems(VerticalAlign.Top)
  }
}

@Component
export struct WorkoutHistoryRow {
  @Prop record: WorkoutRecord

  private details(): string {
    const labels = [this.record.sourceName]
    const energy = workoutEnergy(this.record)
    if (workoutDistance(this.record) > 0 && energy !== null) {
      labels.push(Math.round(energy).toLocaleString() + ' 千卡')
    }
    return labels.join(' · ')
  }

  private pace(): string {
    const distance = workoutDistance(this.record)
    const duration = workoutSeconds(this.record.duration)
    if (distance === 0 || duration === 0) { return '' }
    const swim = this.record.activity === '泳池游泳'
    const pace = Math.round(duration / (distance * (swim ? 10 : 1)))
    return Math.floor(pace / 60).toString() + '′' + (pace % 60).toString().padStart(2, '0') +
      '″/' + (swim ? '100 米' : '公里')
  }

  @Builder
  private mainValue(value: string, unit: string) {
    Text() {
      Span(value).fontSize(DETAIL.value).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
      Span(unit ? ' ' + unit : '').fontSize(DETAIL.metadata).fontColor(HISTORY_SECONDARY)
    }
  }

  build() {
    Row({ space: DETAIL.controlGap }) {
      WorkoutIcon({ activity: this.record.activity, diameter: DETAIL.workoutIcon })
      Column({ space: 5 }) {
        Row({ space: 8 }) {
          Text(this.record.activity).fontSize(DETAIL.body).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
            .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
          Text(dayLabel(this.record.date) + ' ' + this.record.startTime.slice(0, 5))
            .fontSize(DETAIL.metadata).fontColor(HISTORY_SECONDARY)
        }.width('100%')
        Flex({ wrap: FlexWrap.Wrap, alignItems: ItemAlign.Baseline }) {
          if (workoutDistance(this.record) > 0) {
            this.mainValue(Math.round(workoutDistance(this.record) * 1000).toLocaleString(), '米')
            Text(workoutDurationLabel(this.record.duration)).fontSize(DETAIL.body)
              .fontColor(HEALTH_TEXT).margin({ left: DETAIL.controlGap })
            if (this.record.activity === '泳池游泳' || this.record.activity === '户外跑步') {
              Text(this.pace()).fontSize(DETAIL.metadata).fontColor(HISTORY_SECONDARY).margin({ left: DETAIL.controlGap })
            }
          } else if (workoutEnergy(this.record) !== null) {
            this.mainValue(Math.round(workoutEnergy(this.record) ?? 0).toLocaleString(), '千卡')
            Text(workoutDurationLabel(this.record.duration)).fontSize(DETAIL.body)
              .fontColor(HEALTH_TEXT).margin({ left: DETAIL.controlGap })
          } else {
            this.mainValue(workoutDurationLabel(this.record.duration), '')
          }
        }.width('100%')
        Text(this.details()).fontSize(DETAIL.metadata).fontColor(HISTORY_SECONDARY)
        if (this.record.averageHeartRate || this.record.maxHeartRate) {
          Text([this.record.averageHeartRate ? '平均心率 ' + this.record.averageHeartRate : '',
            this.record.maxHeartRate ? '最高心率 ' + this.record.maxHeartRate : '']
            .filter((label: string) => label.length > 0).join(' · ')).fontSize(DETAIL.metadata).fontColor(HISTORY_SECONDARY)
        }
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
    }.width('100%').padding(DETAIL.cardInset).alignItems(VerticalAlign.Top)
  }
}
