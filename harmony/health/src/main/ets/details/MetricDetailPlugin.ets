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
import { MetricMeta, MetricStatus, MetricThresholds, metricMeta, metricStatus, metricUnit, metricValue,
  metricValueText, recordTime, sourceName, statusLabel } from './MetricMeta'
import { MetricDistributionCard } from './MetricDistributionCard'
import { ChartColumn, MonthGroup, PeriodStats, chartColumns, columnScale, monthGroups, periodStats }
  from './MetricPeriod'

interface MetricStatItem {
  label: string
  value: string
  showUnit: boolean
}

@Component
export struct MetricDetailPlugin {
  @Prop @Watch('resetPeriod') metric: Metric = Metric.UricAcid
  @Prop @Watch('refreshStats') records: MetricRecord[] = []
  @State private kind: PeriodKind = PeriodKind.Week
  @State private date: string = todayString()
  @State private selected: number = -1
  @State private stats: PeriodStats = periodStats(this.metric, this.records, this.range(), todayString())

  aboutToAppear(): void {
    this.refreshStats()
  }

  private refreshStats(): void {
    this.stats = periodStats(this.metric, this.records, this.range(), todayString())
  }

  private resetPeriod(): void {
    this.kind = PeriodKind.Week
    this.date = todayString()
    this.selected = -1
    this.refreshStats()
  }

  private selectRange(kind: PeriodKind, date: string): void {
    if (this.kind === kind && this.date === date) { return }
    this.kind = kind
    this.date = date
    this.selected = -1
    this.refreshStats()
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
    const average = this.stats.average
    return average === null ? '–' : metricValueText(this.metric, average)
  }

  private statValue(value: number | null): string {
    return value === null ? '–' : metricValueText(this.metric, value)
  }

  private rateText(rate: number | null): string {
    return rate === null ? '–' : Math.round(rate * 100).toString() + '%'
  }

  private statItems(): MetricStatItem[] {
    const items: MetricStatItem[] = [
      { label: '最高值', value: this.statValue(this.stats.max), showUnit: true },
      { label: '最低值', value: this.statValue(this.stats.min), showUnit: true }
    ]
    if (this.stats.distribution !== null) {
      items.push({ label: '达标率', value: this.rateText(this.stats.normalRate), showUnit: false })
    }
    items.push({ label: '测量天数',
      value: this.stats.recordedDays.toString() + '/' + this.stats.elapsedDays.toString(), showUnit: false })
    return items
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

  /** 统计行：最高值/最低值/达标率/测量天数；无阈值时不显示达标率块 */
  @Builder
  private statRow() {
    Row({ space: DETAIL.controlGap }) {
      ForEach(this.statItems(), (item: MetricStatItem) => {
        Column({ space: 2 }) {
          Text(item.label).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED).maxLines(1)
          Text(item.value).fontSize(DETAIL.value).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
            .maxLines(1).minFontSize(DETAIL.body).maxFontSize(DETAIL.value)
          Text(metricUnit(this.metric)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED).maxLines(1)
            .visibility(item.showUnit ? Visibility.Visible : Visibility.Hidden)
        }.layoutWeight(1).alignItems(HorizontalAlign.Start).justifyContent(FlexAlign.Start)
          .padding(DETAIL.controlGap).borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
      }, (item: MetricStatItem) => item.label + '|' + item.value)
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
      if (this.hasThresholds() && this.stats.distribution !== null) {
        MetricDistributionCard({ metric: this.metric, thresholds: this.meta().thresholds as MetricThresholds,
          distribution: this.stats.distribution })
      }
      Text('记录').fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        .width('100%')
      this.recordList()
    }.width('100%')
  }
}
