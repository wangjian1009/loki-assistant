import { SymbolGlyphModifier } from '@kit.ArkUI'
import { ConfigField, DeviceRecord, MedicationConfigRecord, ScheduledMedication, MedicationDay, MedicationPlan, MedicationRecord, Metric, MetricRecord,
  MetricTrend, TrendDirection, WorkoutRecord } from 'liblokiworkspace.so'
import { DeviceSection } from './DeviceSection'
import { DiarySyncPanel, DiarySyncPanelState } from './DiarySyncPanel'
import { HealthButton } from './HealthButton'
import { dayLabel, StepDay, stepDays, stepScale } from './HealthSteps'
import { DailyBars, HEALTH_ACCENT, HEALTH_BACKGROUND, HEALTH_BAR, HEALTH_BORDER, HEALTH_DANGER,
  HEALTH_DISABLED, HEALTH_MUTED, HEALTH_PREVIOUS, HEALTH_SHADE, HEALTH_TEXT } from './HealthTrend'
import { MetricDetailPlugin } from './details/MetricDetailPlugin'
import { metricName, metricUnit, metricValue,
  sourceName as recordSourceName } from './details/MetricMeta'
import { DeviceRunner } from './importers/device/DeviceRunner'
import { DeviceSync } from './importers/device/DeviceSync'
import { WorkoutCard } from './WorkoutCard'
import { OverviewTime, overviewClockLabel, overviewEntryTime } from './OverviewTime'
import { WorkoutHistory } from './details/WorkoutHistory'
import { DETAIL } from './details/HealthDetailStyle'
import { MedicationHistory, MedicationOverview } from './medication/MedicationOverview'
import { MedicationSettings } from './medication/MedicationSettings'

/** Apple 健康的标志性粉红 systemPink：心脏空态与血糖图标共用 */
const HEALTH_PINK: string = '#FF2D55'

export enum HealthPage {
  Overview,
  Steps,
  Metric,
  Compare,
  Devices,
  Huawei,
  Workouts,
  Medications,
  MedicationPlan
}

@Component
export struct HealthScreen {
  /** 每指标最新一条记录 */
  @Prop records: MetricRecord[] = []
  /** 各指标趋势判定 */
  @Prop trends: MetricTrend[] = []
  /** 全量步数记录 */
  @Prop stepRecords: MetricRecord[] = []
  @Prop workouts: WorkoutRecord[] = []
  @Prop schedule: ScheduledMedication[] = []
  @Prop configRecords: MedicationConfigRecord[] = []
  @Prop emptyConfigRecord: MedicationConfigRecord | null = null
  @Prop medicationDay: MedicationDay | null = null
  @Prop medicationPlans: MedicationPlan[] = []
  @Prop medicationRecords: MedicationRecord[] = []
  @Prop medicationError: string = ''
  @Prop today: string = ''
  /** 已绑定测量设备 */
  @Prop devices: DeviceRecord[] = []
  /** 详情默认插件的选中指标，由 pages/Health.ets 注入 */
  @Prop detailMetric: Metric = Metric.UricAcid
  /** 选中指标的全量记录，详情默认插件数据源 */
  @Prop detailRecords: MetricRecord[] = []
  @Prop importing: boolean = false
  @Prop syncingDiary: boolean = false
  @Prop diaryPanel: DiarySyncPanelState = {}
  @Prop diaryPanelHeight: number = 0
  @Prop notice: string = ''
  @Prop historyError: string = ''
  @Prop loading: boolean = false
  @Prop page: HealthPage = HealthPage.Overview
  /** 页面级同步控制器，由 pages/Health.ets 注入，首页设备区与设备页共用 */
  runner: DeviceRunner | null = null
  onNavigate: (page: HealthPage) => void = () => {}
  onBack: () => void = () => {}
  onImport: () => void = () => {}
  onSyncDiary: (full: boolean) => void = () => {}
  onRetry: () => void = () => {}
  onRegisterPillbox: (serial: string) => Promise<void> = async () => {}
  onSaveMedicationPlan: (plan: MedicationPlan) => Promise<void> = async () => {}
  onClearMedicationPlan: (device: string, compartment: number) => Promise<void> = async () => {}
  onSaveConfiguration: (original: string, fields: ConfigField[]) => Promise<void> = async () => {}
  onDeleteConfiguration: (name: string) => Promise<void> = async () => {}
  onConfirmMedication: (date: string, plan: MedicationPlan) => Promise<void> = async () => {}
  /** 打开指标详情默认插件，由 pages/Health.ets 切页并取全量记录 */
  onOpenMetric: (metric: Metric) => void = () => {}
  @State private range: number = 30
  @State private showRecords: boolean = false
  @State private selectedDay: number = -1
  @State private compareDay: number = 6

  // ── 指标与记录的展示映射 ──────────────────────────────────
  // 共享映射（名称、单位、数值、来源）在 details/MetricMeta.ets，
  // 首页与详情默认插件共用；这里只保留首页特有的图标映射。

  private metricIcon(metric: Metric): Resource {
    if (metric === Metric.Steps) { return $r('sys.symbol.steps') }
    if (metric === Metric.ActiveEnergy) { return $r('sys.symbol.flame') }
    if (metric === Metric.SleepDuration) { return $r('sys.symbol.moon') }
    if (metric === Metric.BodyWeight) { return $r('sys.symbol.body_fat_scale') }
    if (metric === Metric.BloodGlucose) { return $r('sys.symbol.blood_glucose') }
    return $r('sys.symbol.drop')
  }

  /** 指标图标底色，对齐 Apple 健康各类别图标的着色：实心色块配白色符号 */
  private metricColor(metric: Metric): string {
    if (metric === Metric.Steps) { return '#007AFF' }         // systemBlue
    if (metric === Metric.ActiveEnergy) { return HEALTH_PINK }
    if (metric === Metric.SleepDuration) { return '#5856D6' } // systemIndigo
    if (metric === Metric.BodyWeight) { return '#FF9500' }    // systemOrange
    if (metric === Metric.BloodGlucose) { return HEALTH_PINK }
    return '#AF52DE'                                          // systemPurple，尿酸
  }

  private sourceName(record: MetricRecord): string {
    return recordSourceName(this.getUIContext().getHostContext(), record)
  }

  private trendOf(metric: Metric): TrendDirection | undefined {
    const trend = this.trends.find(item => item.metric === metric)
    return trend?.direction
  }

  private trendIcon(direction: TrendDirection): Resource {
    if (direction === TrendDirection.Up) { return $r('sys.symbol.arrow_up') }
    if (direction === TrendDirection.Down) { return $r('sys.symbol.arrow_down') }
    return $r('sys.symbol.arrow_right')
  }

  private trendLabel(direction: TrendDirection): string {
    if (direction === TrendDirection.Up) { return '上升趋势' }
    if (direction === TrendDirection.Down) { return '下降趋势' }
    return '持平'
  }

  private rowTime(record: MetricRecord): number {
    return record.measuredAtMs ?? record.receivedAtMs
  }

  /** 首页行排序：可判定趋势的行按时间倒序在前，记录不足的行在后 */
  private sortedMetrics(): MetricRecord[] {
    const trended = this.records.filter(record => this.trendOf(record.metric) !== undefined)
    const lacking = this.records.filter(record => this.trendOf(record.metric) === undefined)
    trended.sort((a, b) => this.rowTime(b) - this.rowTime(a))
    return trended.concat(lacking)
  }

  /** 有详情入口的指标：步数走独立设计的步数页，Instant 粒度指标走默认插件；睡眠暂不接入 */
  private hasDetail(metric: Metric): boolean {
    return metric === Metric.Steps || metric === Metric.ActiveEnergy || metric === Metric.BodyWeight ||
      metric === Metric.BloodGlucose || metric === Metric.UricAcid
  }

  private rowDetailText(metric: Metric): string {
    if (metric === Metric.Steps) { return '，查看趋势' }
    return this.hasDetail(metric) ? '，查看详情' : ''
  }

  private rowAccessibility(record: MetricRecord): string {
    const trend = this.trendOf(record.metric)
    const trendText = trend === undefined ? '记录不足' : this.trendLabel(trend)
    return metricName(record.metric) + '，' + metricValue(record) + ' ' +
      metricUnit(record.metric) + '，' + this.sourceName(record) + '，' +
      overviewEntryTime(record.date, this.today, this.metricClock(record)) +
      '，' + trendText + this.rowDetailText(record.metric)
  }

  private metricClock(record: MetricRecord): string {
    return record.measuredAtMs === undefined ? '' : overviewClockLabel(new Date(record.measuredAtMs))
  }

  private openSteps(): void {
    this.range = 30
    this.showRecords = false
    this.selectedDay = -1
    this.onNavigate(HealthPage.Steps)
  }

  // ── 首页 ─────────────────────────────────────────────────

  /** 页头「…」菜单项图标 */
  private menuIcon(icon: Resource): SymbolGlyphModifier {
    return new SymbolGlyphModifier(icon).fontSize(18).fontColor([HEALTH_TEXT])
  }

  @Builder
  private headerMenu() {
    Menu() {
      if (this.stepRecords.length > 0) {
        MenuItem({ content: '对照查看', symbolStartIcon: this.menuIcon($r('sys.symbol.histogram')) })
          .contentFont({ size: 15 }).contentFontColor(HEALTH_TEXT)
          .onClick(() => {
            this.compareDay = 6
            this.onNavigate(HealthPage.Compare)
          })
      }
      MenuItem({ content: '设备', symbolStartIcon: this.menuIcon($r('sys.symbol.bluetooth')) })
        .contentFont({ size: 15 }).contentFontColor(HEALTH_TEXT)
        .onClick(() => { this.onNavigate(HealthPage.Devices) })
      MenuItem({ content: '运动健康', symbolStartIcon: this.menuIcon($r('sys.symbol.steps')) })
        .contentFont({ size: 15 }).contentFontColor(HEALTH_TEXT)
        .onClick(() => { this.onNavigate(HealthPage.Huawei) })
      MenuItem({ content: '全量同步', symbolStartIcon: this.menuIcon($r('sys.symbol.arrow_clockwise')) })
        .contentFont({ size: 15 }).contentFontColor(HEALTH_TEXT)
        .enabled(!this.syncingDiary)
        .onClick(() => { this.onSyncDiary(true) })
    }.backgroundColor(Color.White).radius(14)
  }

  @Builder
  private overviewHeader() {
    Row({ space: 8 }) {
      Text('健康概览').fontSize(34).minFontSize(20).maxFontSize(34).maxLines(1)
        .fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).layoutWeight(1)
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.more')).fontSize(21).fontColor([HEALTH_ACCENT])
          .accessibilityLevel('no')
      }.width(44).height(44).padding(0).borderRadius(12).backgroundColor(Color.Transparent)
        .accessibilityText('更多')
        .bindMenu(this.headerMenu(), { placement: Placement.BottomRight })
    }.width('100%').height(52)
  }

  @Builder
  private metricRow(record: MetricRecord) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        Stack() {
          SymbolGlyph(this.metricIcon(record.metric)).fontSize(18).fontColor([Color.White])
            .accessibilityLevel('no')
        }.width(34).height(34).borderRadius(10).backgroundColor(this.metricColor(record.metric))
        Column({ space: 3 }) {
          Text(metricName(record.metric)).fontSize(14).fontWeight(FontWeight.Medium)
            .fontColor(HEALTH_TEXT).maxLines(1)
          Row({ space: 6 }) {
            Text(this.sourceName(record)).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
              .padding({ left: 6, right: 6, top: 2, bottom: 2 })
              .borderRadius(6).backgroundColor(HEALTH_SHADE)
              .textOverflow({ overflow: TextOverflow.Ellipsis })
            OverviewTime({ date: record.date, today: this.today, time: this.metricClock(record) })
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Column({ space: 4 }) {
          if (this.trendOf(record.metric) === undefined) {
            Text('记录不足').fontSize(10).fontColor(HEALTH_MUTED)
              .padding({ left: 6, right: 6, top: 2, bottom: 2 })
              .borderRadius(6).backgroundColor(HEALTH_SHADE)
          } else {
            SymbolGlyph(this.trendIcon(this.trendOf(record.metric) as TrendDirection))
              .fontSize(16).fontColor([HEALTH_MUTED])
              .accessibilityText(this.trendLabel(this.trendOf(record.metric) as TrendDirection))
          }
          Row({ space: 3 }) {
            Text(metricValue(record)).fontSize(22).minFontSize(14).maxFontSize(22)
              .maxLines(1).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
            Text(metricUnit(record.metric)).fontSize(11).fontColor(HEALTH_MUTED)
          }.alignItems(VerticalAlign.Bottom)
        }.alignItems(HorizontalAlign.End)
        if (this.hasDetail(record.metric)) {
          SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_DISABLED])
            .accessibilityLevel('no')
        }
      }.width('100%')
    }.width('100%').padding({ left: 12, right: 12, top: 9, bottom: 9 })
      .backgroundColor(Color.Transparent)
      .accessibilityText(this.rowAccessibility(record))
      .onClick(() => {
        if (record.metric === Metric.Steps) {
          this.openSteps()
        } else if (this.hasDetail(record.metric)) {
          // Instant 粒度指标（体重/血糖/尿酸）进详情默认插件，睡眠暂不给入口
          this.onOpenMetric(record.metric)
        }
      })
  }

  @Builder
  private overview() {
    Column({ space: 10 }) {
      Column() {
        this.overviewHeader()
        DiarySyncPanel({ state: this.diaryPanel, panelHeight: this.diaryPanelHeight })
      }.width('100%')
      this.workoutSection()
      MedicationOverview({ day: this.medicationDay, hasPlans: this.schedule.length > 0, error: this.medicationError,
        onConfirm: this.onConfirmMedication,
        onPlan: () => { this.onNavigate(HealthPage.MedicationPlan) },
        onHistory: () => { this.onNavigate(HealthPage.Medications) } })
      this.sectionHead('健康指标')
      if (this.loading && this.records.length === 0) {
        Column({ space: 10 }) {
          LoadingProgress().width(28).height(28).color(HEALTH_ACCENT).accessibilityLevel('no')
          Text('正在读取健康记录').fontSize(14).fontColor(HEALTH_MUTED)
        }.width('100%').padding(14)
      } else if (this.historyError.length > 0 && this.records.length === 0) {
        Column({ space: 14 }) {
          this.emptyState(this.historyError, $r('sys.symbol.exclamationmark_circle'), '', HEALTH_DANGER)
          Row({ space: 8 }) {
            HealthButton({ label: '重试', primary: true, action: () => { this.onRetry() } })
          }
        }.width('100%')
      } else if (this.records.length === 0) {
        Text('暂无健康指标').fontSize(14).fontColor(HEALTH_MUTED)
          .width('100%').padding(14).borderRadius(10).backgroundColor(Color.White)
      } else {
        this.metricCards()
      }
      this.sectionHead('测量设备')
      DeviceSection({ devices: this.devices, plans: this.medicationPlans, today: this.today, runner: this.runner,
        onSavePlan: this.onSaveMedicationPlan, onClearPlan: this.onClearMedicationPlan,
        onAddDevice: () => { this.onNavigate(HealthPage.Devices) } })
    }.width('100%')
  }

  @Builder
  private workoutSection() {
    this.sectionHead('运动记录')
    if (this.workouts.length > 0) {
      Button({ type: ButtonType.Normal }) {
        WorkoutCard({ record: this.workouts[0], today: this.today })
      }.width('100%').padding(0).borderRadius(10).backgroundColor(Color.White)
        .accessibilityDescription('查看全部运动记录')
        .onClick(() => { this.onNavigate(HealthPage.Workouts) })
    } else {
      Text(this.loading ? '正在读取运动记录' : '暂无运动记录')
        .width('100%').padding(14).borderRadius(10).backgroundColor(Color.White)
        .fontSize(14).fontColor(HEALTH_MUTED)
    }
  }

  @Builder
  private workoutHistory() {
    Column({ space: DETAIL.sectionGap }) {
      this.backHeader('运动记录', true)
      WorkoutHistory({ records: this.workouts })
    }.width('100%')
  }

  /** 首页分区标题。 */
  @Builder
  private sectionHead(title: string) {
    Text(title).width('100%').fontSize(13).fontColor(HEALTH_MUTED)
      .padding({ left: 2, top: 3 })
  }

  /** 指标最新值行合组单卡，行间细分隔线。 */
  @Builder
  private metricCards() {
    Column() {
      ForEach(this.sortedMetrics(), (record: MetricRecord, index: number) => {
        // iOS 分组列表式分隔线：左端内缩到正文，右端到卡片边
        if (index > 0) { Divider().color(HEALTH_BORDER).margin({ left: 56 }) }
        this.metricRow(record)
      }, (record: MetricRecord) => record.metric + '|' + record.date + '|' + record.source.id + '|' + record.value)
    }.width('100%').borderRadius(10).backgroundColor(Color.White)
  }

  @Builder
  private emptyState(label: string, icon: Resource, detail: string = '',
    color: ResourceColor = HEALTH_ACCENT) {
    Column({ space: 10 }) {
      Stack() {
        SymbolGlyph(icon).fontSize(21).fontColor([Color.White]).accessibilityLevel('no')
      }.width(48).height(48).borderRadius(14).backgroundColor(color)
      Text(label).fontSize(16).fontColor(HEALTH_TEXT).fontWeight(FontWeight.Bold)
      if (detail.length > 0) {
        Text(detail).fontSize(13).lineHeight(19).fontColor(HEALTH_MUTED).textAlign(TextAlign.Center)
      }
    }.width('100%').margin({ top: 56 })
  }

  // ── 子页面 ───────────────────────────────────────────────

  @Builder
  private backHeader(title: string, detail: boolean = false) {
    Row({ space: 6 }) {
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(detail ? DETAIL.glyph : 19).fontColor([HEALTH_ACCENT])
      }.width(DETAIL.touchHeight).height(DETAIL.touchHeight).padding(0).backgroundColor(Color.Transparent)
        .accessibilityText('返回').onClick(() => { this.onBack() })
      Text(title).fontSize(detail ? DETAIL.title : 34).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
    }.width('100%').constraintSize({ minHeight: detail ? DETAIL.touchHeight : 52 })
      .margin({ bottom: detail ? 0 : 4 })
  }

  /** 运动健康页：未连接时说明读取范围并授权，已连接时显示导入状态并触发导入。 */
  @Builder
  private huawei() {
    Column({ space: 16 }) {
      this.backHeader('运动健康')
      if (this.stepRecords.length > 0) {
        Column({ space: 10 }) {
          Text('导入状态').fontSize(18).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
          Text(this.notice.length > 0 ? this.notice : '从华为运动健康导入最近 30 天的每日步数，保存在手机上。')
            .fontSize(14).fontColor(HEALTH_MUTED).lineHeight(22)
        }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(10)
          .backgroundColor(Color.White)
        Row() {
          Blank()
          HealthButton({ label: this.importing ? '导入中…' : '立即导入', primary: true,
            disabled: this.importing, action: () => { this.onImport() } })
        }.width('100%')
      } else {
        Column({ space: 10 }) {
          Text('读取范围').fontSize(18).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
          Text('读取最近 30 天的每日步数，用于健康概览和趋势，并保存在手机上。')
            .fontSize(14).fontColor(HEALTH_MUTED).lineHeight(22)
        }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(10)
          .backgroundColor(Color.White)
        Row() {
          Blank()
          HealthButton({ label: '继续授权', primary: true, disabled: this.importing,
            action: () => { this.onImport() } })
        }.width('100%')
      }
    }.width('100%')
  }

  @Builder
  private stepChart(days: StepDay[]) {
    Column({ space: DETAIL.controlGap }) {
      Row() {
        Text('步').fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
        Blank()
        Text('最高刻度 ' + stepScale(days).toLocaleString()).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      }.width('100%')
      DailyBars({ days, maximum: stepScale(days), graphHeight: 132, selected: this.selectedDay,
        gradient: true, onSelect: (index: number) => { this.selectedDay = index } })
      Row() {
        Text(dayLabel(days[0].date)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
        Blank()
        Text(dayLabel(days[days.length - 1].date)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
      }.width('100%')
      if (this.selectedDay >= 0 && this.selectedDay < days.length) {
        Text(this.dayValue(days[this.selectedDay])).fontSize(DETAIL.body).fontColor(HEALTH_TEXT).width('100%')
      }
    }.width('100%').padding(DETAIL.cardInset).backgroundColor(Color.White).borderRadius(DETAIL.cardRadius)
  }

  private dayValue(day: StepDay): string {
    const value = day.steps === null ? '无记录' : day.steps.toLocaleString() + ' 步'
    return dayLabel(day.date) + '　' + value
  }

  private visibleRecords(): MetricRecord[] {
    const days = stepDays(this.stepRecords, this.range)
    if (days.length === 0) { return [] }
    return this.stepRecords.filter(record => record.date >= days[0].date)
  }

  @Builder
  private steps() {
    Column({ space: DETAIL.sectionGap }) {
      this.backHeader('步数', true)
      Row({ space: DETAIL.controlGap }) {
        HealthButton({ label: '趋势', detail: true, active: !this.showRecords,
          action: () => { this.showRecords = false } })
        HealthButton({ label: '记录', detail: true, active: this.showRecords,
          action: () => { this.showRecords = true } })
      }.width('100%')
      Row({ space: DETAIL.controlGap }) {
        HealthButton({ label: '最近 7 天', detail: true, active: this.range === 7,
          action: () => { this.range = 7; this.selectedDay = -1 } })
        HealthButton({ label: '最近 30 天', detail: true, active: this.range === 30,
          action: () => { this.range = 30; this.selectedDay = -1 } })
      }.width('100%')
      if (this.stepRecords.length === 0) {
        Text('此时段无记录').fontSize(DETAIL.body).fontColor(HEALTH_MUTED)
      } else if (this.showRecords) {
        ForEach(this.visibleRecords(), (record: MetricRecord) => {
          Row() {
            Column({ space: 4 }) {
              Text(record.date).fontSize(DETAIL.body).fontColor(HEALTH_TEXT)
              Text(this.sourceName(record)).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start)
            Blank()
            Text() {
              Span(Math.round(record.value).toLocaleString()).fontSize(DETAIL.value)
                .fontColor(HEALTH_TEXT).fontWeight(FontWeight.Bold)
              Span(' 步').fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
            }
          }.width('100%').padding(DETAIL.cardInset).borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
        }, (record: MetricRecord) => record.date + '|' + record.source.id + '|' + record.value)
      } else {
        this.stepChart(stepDays(this.stepRecords, this.range))
      }
    }.width('100%')
  }

  @Builder
  private comparisonChart(days: StepDay[], color: string, scale: number, gradient: boolean) {
    Column({ space: DETAIL.controlGap }) {
      Text(dayLabel(days[0].date) + ' – ' + dayLabel(days[days.length - 1].date)).width('100%')
        .fontSize(DETAIL.body).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      DailyBars({ days, color, gradient, maximum: scale, graphHeight: 94, selected: this.compareDay,
        onSelect: (index: number) => { this.compareDay = index } })
      Text(this.dayValue(days[this.compareDay])).width('100%').fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
    }.width('100%').padding(DETAIL.cardInset).borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
  }

  @Builder
  private compare(current: StepDay[], previous: StepDay[]) {
    Column({ space: DETAIL.sectionGap }) {
      this.backHeader('对照查看', true)
      Text('步数 · 两段各 7 天').width('100%').fontSize(DETAIL.section)
        .fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT)
      if (current.length > 0) {
        this.comparisonChart(current, HEALTH_BAR, stepScale(current.concat(previous)), true)
        this.comparisonChart(previous, HEALTH_PREVIOUS, stepScale(current.concat(previous)), false)
      }
    }.width('100%')
  }

  @Builder
  private devicePage() {
    Column({ space: 14 }) {
      this.backHeader('测量设备')
      DeviceSync({ runner: this.runner, bound: this.devices, today: this.today, plans: this.medicationPlans,
        onRegisterPillbox: this.onRegisterPillbox, onSavePlan: this.onSaveMedicationPlan,
        onClearPlan: this.onClearMedicationPlan })
    }.width('100%')
  }

  /** 指标详情默认插件页：体重、血糖、尿酸等无独立设计详情的指标 */
  @Builder
  private metricDetail() {
    Column({ space: DETAIL.sectionGap }) {
      this.backHeader(metricName(this.detailMetric), true)
      MetricDetailPlugin({ metric: this.detailMetric, records: this.detailRecords })
    }.width('100%')
  }

  private pageInset(): number {
    return this.page === HealthPage.Steps || this.page === HealthPage.Metric ||
      this.page === HealthPage.Workouts || this.page === HealthPage.Compare ? DETAIL.pageInset : 20
  }

  build() {
    Refresh({ refreshing: this.page === HealthPage.Overview && this.syncingDiary }) {
      Scroll() {
        Column() {
          if (this.page === HealthPage.Overview) {
            this.overview()
          } else if (this.page === HealthPage.Huawei) {
            this.huawei()
          } else if (this.page === HealthPage.Steps) {
            this.steps()
          } else if (this.page === HealthPage.Metric) {
            this.metricDetail()
          } else if (this.page === HealthPage.Devices) {
            this.devicePage()
          } else if (this.page === HealthPage.Workouts) {
            this.workoutHistory()
          } else if (this.page === HealthPage.MedicationPlan) {
            MedicationSettings({ schedule: this.schedule, records: this.configRecords,
              emptyRecord: this.emptyConfigRecord, loadError: this.medicationError,
              onBack: this.onBack, onSave: this.onSaveConfiguration, onDelete: this.onDeleteConfiguration })
          } else if (this.page === HealthPage.Medications) {
            Column({ space: DETAIL.sectionGap }) {
              this.backHeader('服药记录', true)
              MedicationHistory({ records: this.medicationRecords, error: this.medicationError, today: this.today })
            }.width('100%')
          } else {
            this.compare(stepDays(this.stepRecords, 7), stepDays(this.stepRecords, 7, 7))
          }
        }.width('100%').constraintSize({ maxWidth: 560 })
          .padding({ left: this.pageInset(), right: this.pageInset(), top: 12, bottom: 24 })
      }.width('100%').height('100%').align(Alignment.Top).scrollBar(BarState.Off)
    }.width('100%').height('100%').backgroundColor(HEALTH_BACKGROUND)
      .pullToRefresh(this.page === HealthPage.Overview && !this.syncingDiary)
      .onRefreshing(() => {
        if (this.page === HealthPage.Overview && !this.syncingDiary) {
          this.onSyncDiary(false)
        }
      })
  }
}
