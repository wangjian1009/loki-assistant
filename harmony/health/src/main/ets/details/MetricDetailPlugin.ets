/**
 * 指标详情默认插件。
 *
 * 「插件」即指标详情：没有特殊处理的指标用本组件展示详情，独立设计详情的
 * 指标不走本组件，在 HealthScreen 的分发处另行接入（当前步数为独立设计，
 * 睡眠暂不提供详情入口）。展示 Meta 与阈值定义在 MetricMeta，周期、列聚合
 * 与统计口径定义在 MetricPeriod。
 *
 * 摘要与按月分组的记录在同一页展示，共用所选日期范围。
 */
import { common } from '@kit.AbilityKit'
import { Metric, MetricRecord } from 'liblokiworkspace.so'
import { DateRange, PeriodKind, periodRange, todayString } from '../HealthDateRange'
import { HealthRangeFilter } from '../HealthRangeFilter'
import { DETAIL } from './HealthDetailStyle'
import { HEALTH_BORDER, HEALTH_MUTED,
  HEALTH_TEXT, PointChart, healthStatusColor, healthStatusFill } from '../HealthTrend'
import { MetricMeta, MetricStatus, metricMeta, metricStatus, metricUnit, metricValue,
  metricValueText, recordTime, sourceName, statusLabel } from './MetricMeta'
import { ChartColumn, MonthGroup, PeriodStats, chartColumns, columnScale, monthGroups, periodStats }
  from './MetricPeriod'

@Component
export struct MetricDetailPlugin {
  @Prop @Watch('resetPeriod') metric: Metric = Metric.UricAcid
  @Prop records: MetricRecord[] = []
  @State private kind: PeriodKind = PeriodKind.Week
  @State private date: string = todayString()
  @State private selected: number = -1

  private resetPeriod(): void {
    this.selectRange(PeriodKind.Week, todayString())
    this.selected = -1
  }

  private selectRange(kind: PeriodKind, date: string): void {
    if (this.kind === kind && this.date === date) { return }
    this.kind = kind
    this.date = date
    this.selected = -1
  }

  private range(): DateRange {
    return periodRange(this.kind, this.date)
  }

  // ── 派生数据 ─────────────────────────────────────────────

  private meta(): MetricMeta {
    return metricMeta(this.metric)
  }

  private hasThresholds(): boolean {
    return this.meta().thresholds !== undefined
  }

  private columns(): ChartColumn[] {
    return chartColumns(this.metric, this.records, this.range(), this.kind)
  }

  private stats(): PeriodStats {
    return periodStats(this.metric, this.records, this.range(), todayString())
  }

  private inRange(): MetricRecord[] {
    const range = this.range()
    return this.records.filter(record =>
      record.metric === this.metric && record.date >= range.from && record.date <= range.to)
  }

  private groups(): MonthGroup[] {
    return monthGroups(this.inRange())
  }

  private context(): common.Context | undefined {
    return this.getUIContext().getHostContext()
  }

  private statusOf(record: MetricRecord): MetricStatus | undefined {
    return metricStatus(record.metric, record.value)
  }

  private recordKey(record: MetricRecord): string {
    return JSON.stringify([record.metric, record.date, record.source.kind, record.source.id,
      record.source.deviceType ?? '', record.measuredAtMs ?? record.receivedAtMs, record.value])
  }

  private averageText(): string {
    const average = this.stats().average
    return average === null ? '–' : metricValueText(this.metric, average)
  }

  private statValue(value: number | null): string {
    return value === null ? '–' : metricValueText(this.metric, value)
  }

  private rateText(): string {
    const rate = this.stats().normalRate
    return rate === null ? '–' : Math.round(rate * 100).toString() + '%'
  }

  private daysText(): string {
    const stats = this.stats()
    return stats.recordedDays.toString() + '/' + stats.elapsedDays.toString()
  }

  /** 选中列文案，类比步数页 dayValue 行 */
  private columnValue(column: ChartColumn): string {
    const value = column.value === null ? '无记录' :
      '平均值 ' + metricValueText(this.metric, column.value) + ' ' + metricUnit(this.metric)
    return column.label + '　' + value
  }

  // ── 视图 ─────────────────────────────────────────────────

  @Builder
  private legendItem(status: MetricStatus, label: string) {
    Row({ space: 4 }) {
      Circle().width(6).height(6).fill(healthStatusColor(status)).accessibilityLevel('no')
      Text(label).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
    }
  }

  /** 摘要白卡：平均值与图例、散点图、选中列文案 */
  @Builder
  private summaryCard() {
    Column({ space: DETAIL.controlGap }) {
      Row() {
        Column({ space: 2 }) {
          Text('平均值').fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
          Row({ space: 4 }) {
            Text(this.averageText()).fontSize(DETAIL.primaryValue).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
            Text(metricUnit(this.metric)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
          }.alignItems(VerticalAlign.Bottom)
        }.alignItems(HorizontalAlign.Start)
        Blank()
        if (this.hasThresholds()) {
          Row({ space: DETAIL.controlGap }) {
            this.legendItem(MetricStatus.High, '高')
            this.legendItem(MetricStatus.Normal, '正常')
            this.legendItem(MetricStatus.Low, '低')
          }
        }
      }.width('100%').alignItems(VerticalAlign.Top)
      PointChart({ columns: this.columns(), maximum: columnScale(this.columns()), graphHeight: 132,
        selected: this.selected, onSelect: (index: number) => { this.selected = index } })
      if (this.selected >= 0 && this.selected < this.columns().length) {
        Text(this.columnValue(this.columns()[this.selected])).fontSize(DETAIL.body).fontColor(HEALTH_TEXT)
          .width('100%')
      }
    }.width('100%')
  }

  @Builder
  private statCard(label: string, value: string, unit: string) {
    Column({ space: 2 }) {
      Text(label).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      Text(value).fontSize(DETAIL.value).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
      if (unit.length > 0) {
        Text(unit).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      }
    }.layoutWeight(1).alignItems(HorizontalAlign.Start).padding(DETAIL.controlGap)
      .borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
  }

  /** 统计行：最高值/最低值/达标率/测量天数；无阈值时不显示达标率块 */
  @Builder
  private statRow() {
    Row({ space: DETAIL.controlGap }) {
      this.statCard('最高值', this.statValue(this.stats().max), metricUnit(this.metric))
      this.statCard('最低值', this.statValue(this.stats().min), metricUnit(this.metric))
      if (this.hasThresholds()) {
        this.statCard('达标率', this.rateText(), '')
      }
      this.statCard('测量天数', this.daysText(), '')
    }.width('100%').alignItems(VerticalAlign.Top)
  }

  @Builder
  private recordCard(record: MetricRecord) {
    Column() {
      Row() {
        Text(recordTime(record)).fontSize(DETAIL.metadata).fontColor(HEALTH_TEXT)
        Blank()
        Text(sourceName(this.context(), record)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      }.width('100%').padding({ left: DETAIL.cardInset, right: DETAIL.cardInset, top: 10, bottom: 8 })
      Divider().color(HEALTH_BORDER).margin({ left: DETAIL.cardInset, right: DETAIL.cardInset })
      Row({ space: 4 }) {
        Text(metricValue(record)).fontSize(DETAIL.value).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Text(metricUnit(record.metric)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
        Blank()
        if (this.statusOf(record) !== undefined) {
          Text(statusLabel(this.statusOf(record) as MetricStatus)).fontSize(DETAIL.metadata)
            .fontWeight(FontWeight.Medium)
            .fontColor(healthStatusColor(this.statusOf(record)))
            .padding({ left: 8, right: 8, top: 3, bottom: 3 })
            .borderRadius(6)
            .backgroundColor(healthStatusFill(this.statusOf(record)))
        }
      }.width('100%').padding({ left: DETAIL.cardInset, right: DETAIL.cardInset, top: 8, bottom: 10 })
        .alignItems(VerticalAlign.Bottom)
    }.width('100%').borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
  }

  /** 所选区间的记录按月分组。 */
  @Builder
  private recordList() {
    if (this.inRange().length === 0) {
      Text('此时段无记录').fontSize(DETAIL.body).fontColor(HEALTH_MUTED)
    } else {
      ForEach(this.groups(), (group: MonthGroup) => {
        Column({ space: DETAIL.controlGap }) {
          Row() {
            Text(group.label).fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          }.width('100%').padding({ left: 2, right: 10, top: 3 })
          ForEach(group.records, (record: MetricRecord) => {
            this.recordCard(record)
          }, (record: MetricRecord) => this.recordKey(record))
        }.width('100%')
      }, (group: MonthGroup) => group.month + '|' + group.records.map(record => this.recordKey(record)).join(';'))
    }
  }

  build() {
    Column({ space: DETAIL.sectionGap }) {
      HealthRangeFilter({
        kind: this.kind,
        date: this.date,
        content: (): void => { this.summaryCard() },
        onChange: (kind: PeriodKind, date: string) => { this.selectRange(kind, date) }
      })
      this.statRow()
      Text('记录').fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        .width('100%')
      this.recordList()
    }.width('100%')
  }
}
