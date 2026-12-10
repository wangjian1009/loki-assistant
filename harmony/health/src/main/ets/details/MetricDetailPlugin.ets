/**
 * 指标详情默认插件。
 *
 * 「插件」即指标详情：没有特殊处理的指标用本组件展示详情，独立设计详情的
 * 指标不走本组件，在 HealthScreen 的分发处另行接入（当前步数为独立设计，
 * 睡眠暂不提供详情入口）。展示 Meta 与阈值定义在 MetricMeta，周期、列聚合
 * 与统计口径定义在 MetricPeriod。
 *
 * 摘要视图：周期切换与平移、平均值、按阈值状态着色的散点图与四项统计；
 * 记录视图：同一区间内的记录按月分组，一次全量显示，不分页。
 */
import { common } from '@kit.AbilityKit'
import { Metric, MetricRecord } from 'liblokiworkspace.so'
import { HealthButton } from '../HealthButton'
import { DETAIL, DETAIL_CONTROL_REGION } from './HealthDetailStyle'
import { HEALTH_ACCENT, HEALTH_BACKGROUND, HEALTH_BORDER, HEALTH_FILL, HEALTH_MUTED,
  HEALTH_TEXT, PointChart, healthStatusColor, healthStatusFill } from '../HealthTrend'
import { MetricMeta, MetricStatus, metricMeta, metricStatus, metricUnit, metricValue,
  metricValueText, recordTime, sourceName, statusLabel } from './MetricMeta'
import { ChartColumn, DateRange, MonthGroup, PeriodKind, PeriodStats, chartColumns,
  columnScale, localDate, monthGroups, periodRange, periodStats, rangeLabel, shiftRange,
  todayString } from './MetricPeriod'

@Component
export struct MetricDetailPlugin {
  @Prop @Watch('resetPeriod') metric: Metric = Metric.UricAcid
  @Prop records: MetricRecord[] = []
  @State private kind: PeriodKind = PeriodKind.Week
  @State private range: DateRange = periodRange(PeriodKind.Week, todayString())
  @State private showRecords: boolean = false
  @State private selected: number = -1
  /** 自定义区间的日期选择层是否显示，及正在修改的是起点还是终点 */
  @State private picking: boolean = false
  @State private pickStart: boolean = true
  @State private picked: Date = new Date()

  /** 切换指标时回到默认周期（本周）与摘要视图 */
  private resetPeriod(): void {
    this.kind = PeriodKind.Week
    this.range = periodRange(PeriodKind.Week, todayString())
    this.selected = -1
    this.showRecords = false
  }

  // ── 派生数据 ─────────────────────────────────────────────

  private meta(): MetricMeta {
    return metricMeta(this.metric)
  }

  private hasThresholds(): boolean {
    return this.meta().thresholds !== undefined
  }

  private columns(): ChartColumn[] {
    return chartColumns(this.metric, this.records, this.range, this.kind)
  }

  private stats(): PeriodStats {
    return periodStats(this.metric, this.records, this.range, todayString())
  }

  private inRange(): MetricRecord[] {
    return this.records.filter(record => record.date >= this.range.from && record.date <= this.range.to)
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

  // ── 交互 ─────────────────────────────────────────────────

  private selectKind(kind: PeriodKind): void {
    if (this.kind === kind) { return }
    this.kind = kind
    this.range = periodRange(kind, todayString())
    this.selected = -1
  }

  private shift(delta: number): void {
    this.range = shiftRange(this.kind, this.range, delta)
    this.selected = -1
  }

  private openPicker(start: boolean): void {
    this.pickStart = start
    this.picked = new Date((start ? this.range.from : this.range.to) + 'T00:00:00')
    this.picking = true
  }

  /** 确认所选日期；起点晚于终点或终点早于起点时把另一端收敛到同一天 */
  private confirmPick(): void {
    const date = localDate(this.picked)
    if (this.pickStart) {
      this.range = { from: date, to: this.range.to < date ? date : this.range.to }
    } else {
      this.range = { from: this.range.from > date ? date : this.range.from, to: date }
    }
    this.selected = -1
    this.picking = false
  }

  // ── 文案 ─────────────────────────────────────────────────

  private kindNoun(): string {
    if (this.kind === PeriodKind.Month) { return '月' }
    if (this.kind === PeriodKind.Quarter) { return '季度' }
    return '周'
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
  private viewToggle() {
    Row({ space: DETAIL.controlGap }) {
      HealthButton({ detail: true, label: '摘要', active: !this.showRecords, action: () => { this.showRecords = false } })
      HealthButton({ detail: true, label: '记录', active: this.showRecords, action: () => { this.showRecords = true } })
    }.width('100%')
  }

  @Builder
  private kindRow() {
    Row({ space: DETAIL.controlGap }) {
      HealthButton({ detail: true, label: '周', active: this.kind === PeriodKind.Week,
        action: () => { this.selectKind(PeriodKind.Week) } })
      HealthButton({ detail: true, label: '月', active: this.kind === PeriodKind.Month,
        action: () => { this.selectKind(PeriodKind.Month) } })
      HealthButton({ detail: true, label: '季', active: this.kind === PeriodKind.Quarter,
        action: () => { this.selectKind(PeriodKind.Quarter) } })
      HealthButton({ detail: true, label: '自定义', active: this.kind === PeriodKind.Custom,
        action: () => { this.selectKind(PeriodKind.Custom) } })
    }.width('100%')
  }

  @Builder
  private arrowButton(icon: Resource, label: string, action: () => void) {
    Button({ type: ButtonType.Normal }) {
      SymbolGlyph(icon).fontSize(DETAIL.glyph).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
    }.width(DETAIL.touchHeight).height(DETAIL.controlHeight).padding(0)
      .borderRadius(DETAIL.controlRadius).backgroundColor(HEALTH_FILL).responseRegion(DETAIL_CONTROL_REGION)
      .accessibilityText(label).onClick(action)
  }

  /** 区间导航行：周/月/季显示 ‹ 区间文案 ›，自定义改为起/止两个日期按钮 */
  @Builder
  private navRow() {
    if (this.kind === PeriodKind.Custom) {
      Row({ space: DETAIL.controlGap }) {
        HealthButton({ detail: true, label: this.range.from, active: false, action: () => { this.openPicker(true) } })
        Text('至').fontSize(DETAIL.body).fontColor(HEALTH_MUTED)
        HealthButton({ detail: true, label: this.range.to, active: false, action: () => { this.openPicker(false) } })
      }.width('100%')
    } else {
      Row({ space: 6 }) {
        this.arrowButton($r('sys.symbol.chevron_left'), '上一' + this.kindNoun(), () => { this.shift(-1) })
        Text(rangeLabel(this.kind, this.range)).fontSize(DETAIL.body).fontWeight(FontWeight.Medium)
          .fontColor(HEALTH_TEXT).textAlign(TextAlign.Center).layoutWeight(1)
        this.arrowButton($r('sys.symbol.chevron_right'), '下一' + this.kindNoun(), () => { this.shift(1) })
      }.width('100%')
    }
  }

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
    }.width('100%').padding(DETAIL.cardInset).backgroundColor(Color.White).borderRadius(DETAIL.cardRadius)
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

  /** 记录视图：区间内记录按月分组，一次全量显示 */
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
          }, (record: MetricRecord) => record.date + '|' + record.source.id + '|' + record.value +
            '|' + record.receivedAtMs)
        }.width('100%')
      }, (group: MonthGroup) => group.month)
    }
  }

  /** 自定义区间的日期选择层 */
  @Builder
  private datePicker() {
    Column({ space: DETAIL.sectionGap }) {
      Text(this.pickStart ? '选择开始日期' : '选择结束日期').fontSize(DETAIL.section)
        .fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      DatePicker({ start: new Date('2000-01-01'), end: new Date(), selected: $$this.picked })
      Row({ space: DETAIL.controlGap }) {
        HealthButton({ detail: true, label: '取消', active: false, action: () => { this.picking = false } })
        HealthButton({ detail: true, label: '确定', primary: true, action: () => { this.confirmPick() } })
      }
    }.width('100%').height('100%').padding({ left: DETAIL.pageInset, right: DETAIL.pageInset })
      .justifyContent(FlexAlign.Center).backgroundColor(HEALTH_BACKGROUND)
  }

  build() {
    Column({ space: DETAIL.sectionGap }) {
      this.viewToggle()
      this.kindRow()
      this.navRow()
      if (this.showRecords) {
        this.recordList()
      } else {
        this.summaryCard()
        this.statRow()
      }
    }.width('100%')
      .bindContentCover($$this.picking, this.datePicker(), { modalTransition: ModalTransition.DEFAULT })
  }
}
