import { DeviceRecord, Health as NativeHealth, Metric, MetricRecord, MetricTrend, SourceKind,
  TrendDirection } from 'liblokiworkspace.so'
import { HealthButton } from './HealthButton'
import { dayLabel, StepDay, stepDays, stepScale } from './HealthSteps'
import { DailyBars, HEALTH_ACCENT, HEALTH_BACKGROUND, HEALTH_BAR, HEALTH_BORDER, HEALTH_DANGER,
  HEALTH_DISABLED, HEALTH_FILL, HEALTH_MUTED, HEALTH_PREVIOUS, HEALTH_SHADE, HEALTH_TEXT } from './HealthTrend'
import { DeviceSync } from './importers/device/DeviceSync'
import { deviceTypeIcon, deviceTypeName, deviceTypeNameText } from './importers/device/DeviceAppearance'

/** Apple 健康的标志性粉红 systemPink：心脏空态与血糖图标共用 */
const HEALTH_PINK: string = '#FF2D55'

export enum HealthPage {
  Overview,
  Sources,
  Authorization,
  Steps,
  Compare,
  Devices
}

/** 设备条上的上次同步时间文案 */
function chipSyncLabel(lastSyncMs: number): string {
  if (lastSyncMs === 0) { return '尚未同步' }
  const date = new Date(lastSyncMs)
  return '同步于 ' + (date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
    date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
}

@Component
export struct HealthScreen {
  /** 每指标最新一条记录 */
  @Prop records: MetricRecord[] = []
  /** 各指标趋势判定 */
  @Prop trends: MetricTrend[] = []
  /** 全量步数记录 */
  @Prop stepRecords: MetricRecord[] = []
  @Prop pending: number = 0
  /** 已绑定测量设备 */
  @Prop devices: DeviceRecord[] = []
  @Prop importing: boolean = false
  @Prop notice: string = ''
  @Prop historyError: string = ''
  @Prop loading: boolean = false
  @Prop page: HealthPage = HealthPage.Overview
  onNavigate: (page: HealthPage) => void = () => {}
  onBack: () => void = () => {}
  onImport: () => void = () => {}
  onRetry: () => void = () => {}
  /** 本机健康数据入口，供测量设备同步使用 */
  openHealth: () => Promise<NativeHealth> = async () => {
    throw new Error('无法连接健康数据')
  }
  @State private search: string = ''
  @State private range: number = 30
  @State private showRecords: boolean = false
  @State private selectedDay: number = -1
  @State private compareDay: number = 6
  /** 点击首页设备条后，进入设备页要自动同步的设备 */
  @State private autoDevice: DeviceRecord | null = null

  // ── 指标与记录的展示映射 ──────────────────────────────────

  private metricName(metric: Metric): string {
    if (metric === Metric.Steps) { return '步数' }
    if (metric === Metric.SleepDuration) { return '睡眠时长' }
    if (metric === Metric.BodyWeight) { return '体重' }
    if (metric === Metric.BloodGlucose) { return '血糖' }
    return '尿酸'
  }

  private metricIcon(metric: Metric): Resource {
    if (metric === Metric.Steps) { return $r('sys.symbol.steps') }
    if (metric === Metric.SleepDuration) { return $r('sys.symbol.moon') }
    if (metric === Metric.BodyWeight) { return $r('sys.symbol.body_fat_scale') }
    if (metric === Metric.BloodGlucose) { return $r('sys.symbol.blood_glucose') }
    return $r('sys.symbol.drop')
  }

  /** 指标图标底色，对齐 Apple 健康各类别图标的着色：实心色块配白色符号 */
  private metricColor(metric: Metric): string {
    if (metric === Metric.Steps) { return '#007AFF' }         // systemBlue
    if (metric === Metric.SleepDuration) { return '#5856D6' } // systemIndigo
    if (metric === Metric.BodyWeight) { return '#FF9500' }    // systemOrange
    if (metric === Metric.BloodGlucose) { return HEALTH_PINK }
    return '#AF52DE'                                          // systemPurple，尿酸
  }

  private metricUnit(metric: Metric): string {
    if (metric === Metric.Steps) { return '步' }
    if (metric === Metric.SleepDuration) { return '分钟' }
    if (metric === Metric.BodyWeight) { return 'kg' }
    if (metric === Metric.BloodGlucose) { return 'mmol/L' }
    return 'µmol/L'
  }

  /** 数值文案：体重、血糖保留一位小数，其余取整 */
  private metricValue(record: MetricRecord): string {
    if (record.metric === Metric.BodyWeight || record.metric === Metric.BloodGlucose) {
      return record.value.toFixed(1)
    }
    return Math.round(record.value).toLocaleString()
  }

  /** 平台来源只显示日期，设备与手动来源到分钟；测量时刻缺失时用接收时间兜底 */
  private recordTime(record: MetricRecord): string {
    if (record.source.kind === SourceKind.HuaweiHealth) { return dayLabel(record.date) }
    const date = new Date(record.measuredAtMs ?? record.receivedAtMs)
    return (date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
      date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
  }

  private sourceName(record: MetricRecord): string {
    if (record.source.kind === SourceKind.HuaweiHealth) { return '华为运动健康' }
    if (record.source.kind === SourceKind.Manual) { return '手动记录' }
    return deviceTypeNameText(this.getUIContext().getHostContext(), record.source.deviceType) ??
      '测量设备'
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
  private visibleRows(): MetricRecord[] {
    const keyword = this.search.trim()
    const rows = this.records.filter(record => this.metricName(record.metric).includes(keyword))
    const trended = rows.filter(record => this.trendOf(record.metric) !== undefined)
    const lacking = rows.filter(record => this.trendOf(record.metric) === undefined)
    trended.sort((a, b) => this.rowTime(b) - this.rowTime(a))
    return trended.concat(lacking)
  }

  private rowAccessibility(record: MetricRecord): string {
    const trend = this.trendOf(record.metric)
    const trendText = trend === undefined ? '记录不足' : this.trendLabel(trend)
    return this.metricName(record.metric) + '，' + this.metricValue(record) + ' ' +
      this.metricUnit(record.metric) + '，' + this.sourceName(record) + ' ' + this.recordTime(record) +
      '，' + trendText + (record.metric === Metric.Steps ? '，查看趋势' : '')
  }

  private openSteps(): void {
    this.range = 30
    this.showRecords = false
    this.selectedDay = -1
    this.onNavigate(HealthPage.Steps)
  }

  // ── 首页 ─────────────────────────────────────────────────

  @Builder
  private headerAction(label: string, icon: Resource, selected: boolean, action: () => void) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 5 }) {
        SymbolGlyph(icon).fontSize(16).fontColor([HEALTH_ACCENT])
          .accessibilityLevel('no')
        Text(label).fontSize(15).fontWeight(FontWeight.Medium).maxLines(1)
          .fontColor(HEALTH_ACCENT)
      }
    }.height(44).padding({ left: 10, right: 10 }).borderRadius(10)
      .backgroundColor(selected ? HEALTH_FILL : Color.Transparent)
      .accessibilityText(label).onClick(action)
  }

  @Builder
  private overviewHeader() {
    Row({ space: 8 }) {
      Text('健康概览').fontSize(34).minFontSize(20).maxFontSize(34).maxLines(1)
        .fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).layoutWeight(1)
      if (this.records.length > 0) {
        this.headerAction('数据来源', $r('sys.symbol.slider_horizontal_2'), false,
          () => { this.onNavigate(HealthPage.Sources) })
      }
      if (this.stepRecords.length > 0) {
        this.headerAction('对照查看', $r('sys.symbol.histogram'), true, () => {
          this.compareDay = 6
          this.onNavigate(HealthPage.Compare)
        })
      }
    }.width('100%').height(52)
  }

  @Builder
  private searchField() {
    Row({ space: 8 }) {
      SymbolGlyph($r('sys.symbol.magnifyingglass')).fontSize(17).fontColor([HEALTH_MUTED])
        .accessibilityLevel('no')
      TextInput({ placeholder: '搜索指标', text: this.search })
        .fontSize(15).fontColor(HEALTH_TEXT).placeholderColor(HEALTH_MUTED).padding(0)
        .backgroundColor(Color.Transparent).height(38).layoutWeight(1)
        .accessibilityText('搜索指标').onChange((value: string) => { this.search = value })
      if (this.search.length > 0) {
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.xmark')).fontSize(15).fontColor([HEALTH_MUTED])
        }.width(36).height(36).padding(0).backgroundColor(Color.Transparent)
          .accessibilityText('清除搜索').onClick(() => { this.search = '' })
      }
    }.width('100%').height(40).padding({ left: 12, right: 4 }).borderRadius(10)
      .backgroundColor(HEALTH_SHADE)
  }

  @Builder
  private deviceChips() {
    Scroll() {
      Row({ space: 8 }) {
        ForEach(this.devices, (device: DeviceRecord) => {
          Button({ type: ButtonType.Normal }) {
            Row({ space: 6 }) {
              if (deviceTypeIcon(device.deviceType) !== null) {
                Image(deviceTypeIcon(device.deviceType) as Resource)
                  .width(16).height(16).borderRadius(5).accessibilityLevel('no')
              }
              Column({ space: 1 }) {
                Text(deviceTypeName(device.deviceType) ?? device.name)
                  .fontSize(13).fontWeight(FontWeight.Medium)
                  .fontColor(HEALTH_TEXT).maxLines(1)
                Text(chipSyncLabel(device.lastSyncMs)).fontSize(10).fontColor(HEALTH_MUTED).maxLines(1)
              }.alignItems(HorizontalAlign.Start)
            }
          }.padding({ left: 10, right: 10, top: 6, bottom: 6 })
            .backgroundColor(Color.White).borderRadius(10)
            .accessibilityText((deviceTypeNameText(this.getUIContext().getHostContext(),
              device.deviceType) ?? device.name) + '，' +
              chipSyncLabel(device.lastSyncMs) + '，点按同步')
            .onClick(() => {
              this.autoDevice = device
              this.onNavigate(HealthPage.Devices)
            })
        }, (device: DeviceRecord) => device.deviceId + '|' + device.lastSyncMs)
        Button({ type: ButtonType.Normal }) {
          Row({ space: 5 }) {
            SymbolGlyph($r('sys.symbol.plus')).fontSize(13).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
            Text('添加设备').fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT).maxLines(1)
          }
        }.padding({ left: 10, right: 10, top: 6, bottom: 6 })
          .backgroundColor(Color.White).borderRadius(10)
          .accessibilityText('添加设备').onClick(() => { this.onNavigate(HealthPage.Devices) })
      }
    }.scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)
      .width('100%').align(Alignment.Start)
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
          Text(this.metricName(record.metric)).fontSize(14).fontWeight(FontWeight.Medium)
            .fontColor(HEALTH_TEXT).maxLines(1)
          Row({ space: 6 }) {
            Text(this.sourceName(record)).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
              .padding({ left: 6, right: 6, top: 2, bottom: 2 })
              .borderRadius(6).backgroundColor(HEALTH_SHADE)
            Text(this.recordTime(record)).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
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
            Text(this.metricValue(record)).fontSize(22).minFontSize(14).maxFontSize(22)
              .maxLines(1).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
            Text(this.metricUnit(record.metric)).fontSize(11).fontColor(HEALTH_MUTED)
          }.alignItems(VerticalAlign.Bottom)
        }.alignItems(HorizontalAlign.End)
        if (record.metric === Metric.Steps) {
          SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_DISABLED])
            .accessibilityLevel('no')
        }
      }.width('100%')
    }.width('100%').padding({ left: 12, right: 12, top: 9, bottom: 9 })
      .backgroundColor(Color.Transparent)
      .accessibilityText(this.rowAccessibility(record))
      .onClick(() => {
        if (record.metric === Metric.Steps) { this.openSteps() }
      })
  }

  @Builder
  private overview() {
    Column({ space: 10 }) {
      this.overviewHeader()
      if (this.records.length > 0 && (this.records.length >= 6 || this.search.length > 0)) {
        this.searchField()
      }
      if (this.loading && this.records.length === 0) {
        Column({ space: 10 }) {
          LoadingProgress().width(28).height(28).color(HEALTH_ACCENT).accessibilityLevel('no')
          Text('正在读取健康记录').fontSize(14).fontColor(HEALTH_MUTED)
        }.width('100%').margin({ top: 84 })
      } else if (this.historyError.length > 0 && this.records.length === 0) {
        Column({ space: 14 }) {
          this.emptyState(this.historyError, $r('sys.symbol.exclamationmark_circle'), '', HEALTH_DANGER)
          Row({ space: 8 }) {
            HealthButton({ label: '重试', primary: true, action: () => { this.onRetry() } })
            HealthButton({ label: '数据来源', active: false,
              action: () => { this.onNavigate(HealthPage.Sources) } })
          }
        }.width('100%')
      } else if (this.records.length === 0) {
        Column({ space: 12 }) {
          this.emptyState('暂无健康记录', $r('sys.symbol.heart'),
            '连接数据来源后，各指标的最新值与趋势会显示在这里。', HEALTH_PINK)
          this.sourceRow('华为运动健康', '导入每日步数', $r('sys.symbol.steps'), '连接', true, () => {
            this.onNavigate(HealthPage.Authorization)
          })
          this.sourceRow('蓝牙测量设备', '绑定设备并读取历史记录', $r('sys.symbol.bluetooth'), '添加', true, () => {
            this.autoDevice = null
            this.onNavigate(HealthPage.Devices)
          })
        }.width('100%')
      } else if (this.visibleRows().length === 0) {
        this.emptyState('未找到匹配的指标', $r('sys.symbol.magnifyingglass'), '', HEALTH_MUTED)
      } else if (this.search.trim().length > 0) {
        this.sectionHead('搜索结果', '')
        this.metricCards()
      } else {
        if (this.devices.length > 0) {
          this.sectionHead('测量设备', '点按同步')
          this.deviceChips()
        }
        this.sectionHead('健康指标', '各指标最新值')
        this.metricCards()
      }
    }.width('100%')
  }

  /** 分区小标题行：左标题、右说明。 */
  @Builder
  private sectionHead(title: string, detail: string) {
    Row() {
      Text(title).fontSize(13).fontColor(HEALTH_MUTED)
      Blank()
      if (detail.length > 0) {
        Text(detail).fontSize(12).fontColor(HEALTH_MUTED)
      }
    }.width('100%').padding({ left: 2, right: 10, top: 3 })
  }

  /** 指标最新值行合组单卡，行间细分隔线。 */
  @Builder
  private metricCards() {
    Column() {
      ForEach(this.visibleRows(), (record: MetricRecord, index: number) => {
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
  private backHeader(title: string) {
    Row({ space: 6 }) {
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(19).fontColor([HEALTH_ACCENT])
      }.width(44).height(44).padding(0).borderRadius(14).backgroundColor(Color.Transparent)
        .accessibilityText('返回').onClick(() => {
          this.autoDevice = null
          this.onBack()
        })
      Text(title).fontSize(34).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).layoutWeight(1)
    }.width('100%').height(52).margin({ bottom: 4 })
  }

  @Builder
  private sourceRow(title: string, detail: string, icon: Resource, actionLabel: string, enabled: boolean,
    action: () => void) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 12 }) {
        Stack() {
          SymbolGlyph(icon).fontSize(20).fontColor([Color.White]).accessibilityLevel('no')
        }.width(42).height(42).borderRadius(13).backgroundColor(HEALTH_ACCENT)
        Column({ space: 3 }) {
          Text(title).fontSize(16).fontColor(HEALTH_TEXT).fontWeight(FontWeight.Medium).width('100%')
          Text(detail).fontSize(13).fontColor(HEALTH_MUTED).lineHeight(18).width('100%')
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Text(actionLabel).fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT)
        if (enabled) {
          SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(14).fontColor([HEALTH_DISABLED])
            .accessibilityLevel('no')
        }
      }.width('100%')
    }.width('100%').padding(14).borderRadius(10).backgroundColor(Color.White)
      .enabled(enabled)
      .accessibilityText(title + '，' + detail + '，' + actionLabel).onClick(action)
  }

  @Builder
  private dataSources() {
    Column({ space: 20 }) {
      this.backHeader('数据来源')
      Column({ space: 8 }) {
        Text('平台导入').width('100%').fontSize(14).fontColor(HEALTH_MUTED).fontWeight(FontWeight.Medium)
        this.sourceRow('华为运动健康', '导入每日步数', $r('sys.symbol.cloud'),
          this.importing ? '导入中…' : (this.stepRecords.length > 0 ? '导入' : '连接'), !this.importing, () => {
            if (this.stepRecords.length > 0) {
              this.onImport()
            } else {
              this.onNavigate(HealthPage.Authorization)
            }
          })
        if (this.notice.length > 0) {
          Text(this.notice).fontSize(13).fontColor(HEALTH_MUTED).width('100%')
        }
        if (this.pending > 0) {
          Text(this.pending.toString() + ' 条记录待同步').width('100%').fontSize(13).fontColor(HEALTH_MUTED)
        }
      }.width('100%')
      Column({ space: 8 }) {
        Text('测量设备').width('100%').fontSize(14).fontColor(HEALTH_MUTED).fontWeight(FontWeight.Medium)
        this.sourceRow('蓝牙测量设备',
          this.devices.length > 0 ? '已绑定 ' + this.devices.length.toString() + ' 台' : '绑定设备并读取历史记录',
          $r('sys.symbol.bluetooth'), this.devices.length > 0 ? '管理' : '添加', true, () => {
            this.autoDevice = null
            this.onNavigate(HealthPage.Devices)
          })
      }.width('100%')
    }.width('100%')
  }

  @Builder
  private authorize() {
    Column({ space: 16 }) {
      this.backHeader('华为运动健康')
      Column({ space: 10 }) {
        Text('读取范围').fontSize(18).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Text('读取最近 30 天的每日步数，用于健康概览和趋势，并保存在手机上。')
          .fontSize(14).fontColor(HEALTH_MUTED).lineHeight(22)
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(10)
        .backgroundColor(Color.White)
      Row() {
        Blank()
        HealthButton({ label: '继续授权', primary: true, disabled: this.importing, action: () => {
          this.onNavigate(HealthPage.Sources)
          this.onImport()
        } })
      }.width('100%')
    }.width('100%')
  }

  @Builder
  private stepChart(days: StepDay[]) {
    Column({ space: 12 }) {
      Row() {
        Text('步').fontSize(13).fontColor(HEALTH_MUTED)
        Blank()
        Text('最高刻度 ' + stepScale(days).toLocaleString()).fontSize(12).fontColor(HEALTH_MUTED)
      }.width('100%')
      DailyBars({ days, maximum: stepScale(days), graphHeight: 132, selected: this.selectedDay,
        gradient: true, onSelect: (index: number) => { this.selectedDay = index } })
      Row() {
        Text(dayLabel(days[0].date)).fontSize(12).fontColor(HEALTH_MUTED)
        Blank()
        Text(dayLabel(days[days.length - 1].date)).fontSize(12).fontColor(HEALTH_MUTED)
      }.width('100%')
      if (this.selectedDay >= 0 && this.selectedDay < days.length) {
        Text(this.dayValue(days[this.selectedDay])).fontSize(14).fontColor(HEALTH_TEXT).width('100%')
      }
    }.width('100%').padding(16).backgroundColor(Color.White).borderRadius(10)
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
    Column({ space: 14 }) {
      this.backHeader('步数')
      Row({ space: 8 }) {
        HealthButton({ label: '趋势', active: !this.showRecords, action: () => { this.showRecords = false } })
        HealthButton({ label: '记录', active: this.showRecords, action: () => { this.showRecords = true } })
      }.width('100%')
      Row({ space: 8 }) {
        HealthButton({ label: '最近 7 天', active: this.range === 7,
          action: () => { this.range = 7; this.selectedDay = -1 } })
        HealthButton({ label: '最近 30 天', active: this.range === 30,
          action: () => { this.range = 30; this.selectedDay = -1 } })
      }.width('100%')
      if (this.stepRecords.length === 0) {
        Text('此时段无记录').fontSize(14).fontColor(HEALTH_MUTED)
      } else if (this.showRecords) {
        ForEach(this.visibleRecords(), (record: MetricRecord) => {
          Row() {
            Column({ space: 4 }) {
              Text(record.date).fontSize(14).fontColor(HEALTH_TEXT)
              Text(this.sourceName(record)).fontSize(12).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start)
            Blank()
            Text(Math.round(record.value).toLocaleString() + ' 步').fontSize(16)
              .fontColor(HEALTH_TEXT).fontWeight(FontWeight.Medium)
          }.width('100%').padding(14).borderRadius(10).backgroundColor(Color.White)
        }, (record: MetricRecord) => record.date + '|' + record.source.id + '|' + record.value)
      } else {
        this.stepChart(stepDays(this.stepRecords, this.range))
      }
    }.width('100%')
  }

  @Builder
  private comparisonChart(days: StepDay[], color: string, scale: number, gradient: boolean) {
    Column({ space: 10 }) {
      Text(dayLabel(days[0].date) + ' – ' + dayLabel(days[days.length - 1].date)).width('100%')
        .fontSize(14).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      DailyBars({ days, color, gradient, maximum: scale, graphHeight: 94, selected: this.compareDay,
        onSelect: (index: number) => { this.compareDay = index } })
      Text(this.dayValue(days[this.compareDay])).width('100%').fontSize(13).fontColor(HEALTH_MUTED)
    }.width('100%').padding(14).borderRadius(10).backgroundColor(Color.White)
  }

  @Builder
  private compare(current: StepDay[], previous: StepDay[]) {
    Column({ space: 14 }) {
      this.backHeader('对照查看')
      Text('步数 · 两段各 7 天').width('100%').fontSize(16).fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT)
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
      DeviceSync({ openHealth: this.openHealth, autoDevice: this.autoDevice, onDeviceChange: this.onRetry })
    }.width('100%')
  }

  build() {
    Scroll() {
      Column() {
        if (this.page === HealthPage.Overview) {
          this.overview()
        } else if (this.page === HealthPage.Sources) {
          this.dataSources()
        } else if (this.page === HealthPage.Authorization) {
          this.authorize()
        } else if (this.page === HealthPage.Steps) {
          this.steps()
        } else if (this.page === HealthPage.Devices) {
          this.devicePage()
        } else {
          this.compare(stepDays(this.stepRecords, 7), stepDays(this.stepRecords, 7, 7))
        }
      }.width('100%').constraintSize({ maxWidth: 560 }).padding({ left: 20, right: 20, top: 12, bottom: 24 })
    }.width('100%').height('100%').align(Alignment.Top).scrollBar(BarState.Off).backgroundColor(HEALTH_BACKGROUND)
  }
}
