import { Metric } from 'liblokiworkspace.so'
import { HEALTH_MUTED, HEALTH_SHADE, HEALTH_TEXT, healthStatusColor } from '../HealthTrend'
import { DETAIL } from './HealthDetailStyle'
import { MetricStatus, MetricThresholds, metricUnit, statusLabel } from './MetricMeta'
import { MetricDistribution } from './MetricPeriod'

@Component
export struct MetricDistributionCard {
  @Prop metric: Metric
  @Prop thresholds: MetricThresholds
  @Prop distribution: MetricDistribution

  private count(): number {
    return this.distribution.normal + this.distribution.high + this.distribution.low
  }

  private statusCount(status: MetricStatus): number {
    if (status === MetricStatus.High) { return this.distribution.high }
    if (status === MetricStatus.Low) { return this.distribution.low }
    return this.distribution.normal
  }

  @Builder
  private statusRow(status: MetricStatus) {
    Row({ space: DETAIL.controlGap }) {
      Circle().width(8).height(8).fill(healthStatusColor(status)).accessibilityLevel('no')
      Text(statusLabel(status)).fontSize(DETAIL.body).fontColor(HEALTH_TEXT).width(36)
      Text(this.statusCount(status).toLocaleString() + ' 次').fontSize(DETAIL.body).fontColor(HEALTH_TEXT)
      Blank()
      Text(Math.round(this.statusCount(status) / this.count() * 100).toString() + '%')
        .fontSize(DETAIL.body).fontColor(HEALTH_TEXT).textAlign(TextAlign.End)
    }.width('100%').constraintSize({ minHeight: 24 })
  }

  build() {
    Column({ space: DETAIL.controlGap }) {
      Text('水平分布').fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      Text('正常范围 ' + this.thresholds.low.toString() + '–' + this.thresholds.high.toString() +
        ' ' + metricUnit(this.metric)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      if (this.count() > 0) {
        Row({ space: DETAIL.sectionGap }) {
          Column({ space: 4 }) {
            this.statusRow(MetricStatus.Normal)
            this.statusRow(MetricStatus.High)
            this.statusRow(MetricStatus.Low)
          }.layoutWeight(1)
          DataPanel({
            values: [this.distribution.normal, this.distribution.high, this.distribution.low],
            max: this.count(),
            type: DataPanelType.Circle
          }).width(104).height(104).strokeWidth(12).closeEffect(true).trackBackgroundColor(HEALTH_SHADE)
            .valueColors([healthStatusColor(MetricStatus.Normal), healthStatusColor(MetricStatus.High),
              healthStatusColor(MetricStatus.Low)]).accessibilityLevel('no')
        }.width('100%')
      } else {
        Text('此时段无记录').fontSize(DETAIL.body).fontColor(HEALTH_MUTED)
      }
    }.width('100%').padding(DETAIL.cardInset).alignItems(HorizontalAlign.Start)
      .borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
  }
}
