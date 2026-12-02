import { Health as NativeHealth } from 'liblokiworkspace.so'
import { dayLabel, StepDay, StepRecord, stepDays, stepScale } from './HealthSteps'
import { DailyBars, HEALTH_ACCENT, HEALTH_BACKGROUND, HEALTH_BORDER, HEALTH_FILL, HEALTH_MUTED,
  HEALTH_PREVIOUS, HEALTH_TEXT } from './HealthTrend'
import { DeviceSync } from './importers/device/DeviceSync'

export { StepRecord } from './HealthSteps'

export enum HealthPage {
  Overview,
  Sources,
  Authorization,
  Steps,
  Compare,
  Devices
}

@Component
struct HealthButton {
  @Prop label: string = ''
  @Prop disabled: boolean = false
  @Prop add: boolean = false
  @Prop active: boolean = true
  @Prop primary: boolean = false
  action: () => void = () => {}

  build() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 7 }) {
        if (this.add) {
          SymbolGlyph($r('sys.symbol.plus')).fontSize(18).fontColor([Color.White]).accessibilityLevel('no')
        }
        Text(this.label).fontSize(this.primary ? 15 : 14).fontWeight(FontWeight.Medium)
          .fontColor(this.active ? Color.White : HEALTH_ACCENT)
      }
    }.width(this.primary ? 210 : undefined).height(this.primary ? 50 : 44)
      .padding({ left: 14, right: 14 }).borderRadius(this.primary ? 14 : 12)
      .backgroundColor(this.active ? HEALTH_ACCENT : HEALTH_FILL)
      .enabled(!this.disabled).accessibilityText(this.label).onClick(() => { this.action() })
  }
}

@Component
export struct HealthScreen {
  @Prop records: StepRecord[] = []
  @Prop pending: number = 0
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

  private searchMatches(): boolean {
    return '步数'.includes(this.search.trim())
  }

  private openSteps(): void {
    this.range = 30
    this.showRecords = false
    this.selectedDay = -1
    this.onNavigate(HealthPage.Steps)
  }

  @Builder
  private headerAction(label: string, icon: Resource, selected: boolean, enabled: boolean, action: () => void) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 5 }) {
        SymbolGlyph(icon).fontSize(16).fontColor([enabled ? HEALTH_ACCENT : '#829691'])
          .accessibilityLevel('no')
        Text(label).fontSize(13).fontWeight(FontWeight.Medium).maxLines(1)
          .fontColor(enabled ? HEALTH_ACCENT : '#728981')
      }
    }.height(44).padding({ left: 10, right: 10 })
      .backgroundColor(enabled ? (selected ? '#DDECE4' : Color.White) : '#E4ECE8')
      .border({ width: enabled ? 1 : 0, color: '#CFE1D7', radius: 14 })
      .enabled(enabled).accessibilityText(label).onClick(action)
  }

  @Builder
  private overviewHeader() {
    Row({ space: 8 }) {
      Text('健康概览').fontSize(28).minFontSize(16).maxFontSize(28).maxLines(1)
        .fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).layoutWeight(1)
      if (this.records.length > 0) {
        this.headerAction('数据来源', $r('sys.symbol.slider_horizontal_2'), false, true,
          () => { this.onNavigate(HealthPage.Sources) })
        this.headerAction('对照查看', $r('sys.symbol.histogram'), true, true, () => {
          this.compareDay = 6
          this.onNavigate(HealthPage.Compare)
        })
      } else {
        this.headerAction('对照查看', $r('sys.symbol.histogram'), true, false, () => {})
      }
    }.width('100%').height(44)
  }

  @Builder
  private searchField() {
    Row({ space: 8 }) {
      SymbolGlyph($r('sys.symbol.magnifyingglass')).fontSize(19).fontColor([HEALTH_MUTED])
        .accessibilityLevel('no')
      TextInput({ placeholder: '搜索指标', text: this.search })
        .fontSize(15).fontColor(HEALTH_TEXT).placeholderColor(HEALTH_MUTED).padding(0)
        .backgroundColor(Color.Transparent).height(46).layoutWeight(1)
        .accessibilityText('搜索指标').onChange((value: string) => { this.search = value })
      if (this.search.length > 0) {
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.xmark')).fontSize(15).fontColor([HEALTH_MUTED])
        }.width(44).height(44).padding(0).backgroundColor(Color.Transparent)
          .accessibilityText('清除搜索').onClick(() => { this.search = '' })
      }
    }.width('100%').height(48).padding({ left: 14, right: 6 }).borderRadius(15)
      .border({ width: this.records.length > 0 ? 1 : 0, color: '#CFE1D7' })
      .backgroundColor(this.records.length > 0 ? Color.White : '#E4ECE8')
      .enabled(this.records.length > 0)
  }

  @Builder
  private overview() {
    Column({ space: 14 }) {
      this.overviewHeader()
      this.searchField()
      if (this.loading && this.records.length === 0) {
        LoadingProgress().width(32).height(32).color(HEALTH_ACCENT).margin({ top: 84 })
          .accessibilityText('正在读取健康记录')
      } else if (this.historyError.length > 0 && this.records.length === 0) {
        this.emptyState(this.historyError, $r('sys.symbol.exclamationmark_circle'))
        HealthButton({ label: '重试', primary: true, action: () => { this.onRetry() } })
        HealthButton({ label: '数据来源', primary: true, action: () => { this.onNavigate(HealthPage.Sources) } })
      } else if (this.records.length === 0) {
        this.emptyState('暂无健康记录', $r('sys.symbol.heart'))
        HealthButton({ label: '添加数据来源', primary: true, add: true,
          action: () => { this.onNavigate(HealthPage.Sources) } })
      } else if (!this.searchMatches()) {
        this.emptyState('未找到匹配的指标', $r('sys.symbol.magnifyingglass'))
      } else {
        Row() {
          Text(this.search.trim() ? '搜索结果' : '健康指标')
            .fontSize(14).fontColor(HEALTH_ACCENT).fontWeight(FontWeight.Medium)
          Blank()
          Text('近 7 天 · 截至各卡日期').fontSize(12).fontColor(HEALTH_MUTED)
        }.width('100%').padding({ left: 2, right: 10, top: 3 })
        this.stepsCard(this.records[0], stepDays(this.records, 7))
      }
    }.width('100%')
  }

  @Builder
  private emptyState(label: string, icon: Resource) {
    Column({ space: 10 }) {
      Stack() {
        SymbolGlyph(icon).fontSize(23).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
      }.width(56).height(56).borderRadius(17).backgroundColor(HEALTH_FILL)
      Text(label).fontSize(18).fontColor(HEALTH_TEXT).fontWeight(FontWeight.Bold)
    }.width('100%').margin({ top: 80 })
  }

  @Builder
  private stepsCard(latest: StepRecord, days: StepDay[]) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 12 }) {
        Stack() {
          SymbolGlyph($r('sys.symbol.steps')).fontSize(21).fontColor([HEALTH_ACCENT])
            .accessibilityLevel('no')
        }.width(40).height(40).borderRadius(12).backgroundColor(HEALTH_FILL)
        Column({ space: 2 }) {
          Text('步数').fontSize(14).fontColor(HEALTH_TEXT).fontWeight(FontWeight.Medium)
          Row({ space: 3 }) {
            Text(latest.steps.toLocaleString()).fontSize(27).minFontSize(15).maxFontSize(27)
              .maxLines(1).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
            Text('步').fontSize(13).fontColor(HEALTH_MUTED)
          }.alignItems(VerticalAlign.Bottom)
          Text(dayLabel(latest.date)).fontSize(12).fontColor(HEALTH_MUTED)
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Column() {
          DailyBars({ days, maximum: stepScale(days), compact: true })
        }.width('32%').accessibilityLevel('no-hide-descendants')
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_MUTED])
          .accessibilityLevel('no')
      }.width('100%').height('100%')
    }.width('100%').height(90).padding({ left: 12, right: 12 })
      .backgroundColor(Color.White).border({ width: 1, color: HEALTH_BORDER, radius: 17 })
      .accessibilityText('步数，' + latest.steps.toLocaleString() + ' 步，' + dayLabel(latest.date) + '，查看趋势')
      .onClick(() => { this.openSteps() })
  }

  @Builder
  private backHeader(title: string) {
    Row({ space: 6 }) {
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(19).fontColor([HEALTH_ACCENT])
      }.width(44).height(44).padding(0).borderRadius(14).backgroundColor(Color.White)
        .accessibilityText('返回').onClick(() => { this.onBack() })
      Text(title).fontSize(24).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
    }.width('100%').height(44).margin({ bottom: 4 })
  }

  @Builder
  private dataSources() {
    Column({ space: 14 }) {
      this.backHeader('数据来源')
      Text('平台导入').width('100%').fontSize(14).fontColor(HEALTH_ACCENT).fontWeight(FontWeight.Medium)
      Column({ space: 10 }) {
        Text('华为运动健康').fontSize(18).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Text('每日步数').fontSize(14).fontColor(HEALTH_MUTED)
        if (this.notice.length > 0) {
          Text(this.notice).fontSize(14).fontColor(HEALTH_MUTED)
        }
        HealthButton({
          label: this.importing ? '正在导入…' : (this.records.length > 0 ? '立即导入' : '连接华为运动健康'),
          primary: true,
          disabled: this.importing,
          action: () => {
            if (this.records.length > 0) {
              this.onImport()
            } else {
              this.onNavigate(HealthPage.Authorization)
            }
          }
        })
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(17)
        .backgroundColor(Color.White).border({ width: 1, color: HEALTH_BORDER })
      if (this.pending > 0) {
        Text(this.pending.toString() + ' 条记录待同步').width('100%').fontSize(13).fontColor(HEALTH_MUTED)
      }
      Text('测量设备').width('100%').fontSize(14).fontColor(HEALTH_ACCENT).fontWeight(FontWeight.Medium)
        .padding({ top: 10 })
      Column({ space: 10 }) {
        Text('添加测量设备').fontSize(18).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Text('扫描并绑定蓝牙测量设备，把设备上的历史记录读到本机。')
          .fontSize(14).fontColor(HEALTH_MUTED)
        HealthButton({
          label: '扫描设备',
          primary: true,
          action: () => { this.onNavigate(HealthPage.Devices) }
        })
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(17)
        .backgroundColor(Color.White).border({ width: 1, color: HEALTH_BORDER })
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
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16).borderRadius(17)
        .backgroundColor(Color.White).border({ width: 1, color: HEALTH_BORDER })
      HealthButton({ label: '继续授权', primary: true, disabled: this.importing, action: () => {
        this.onNavigate(HealthPage.Sources)
        this.onImport()
      } })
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
        onSelect: (index: number) => { this.selectedDay = index } })
      Row() {
        Text(dayLabel(days[0].date)).fontSize(12).fontColor(HEALTH_MUTED)
        Blank()
        Text(dayLabel(days[days.length - 1].date)).fontSize(12).fontColor(HEALTH_MUTED)
      }.width('100%')
      if (this.selectedDay >= 0 && this.selectedDay < days.length) {
        Text(this.dayValue(days[this.selectedDay])).fontSize(14).fontColor(HEALTH_TEXT).width('100%')
      }
    }.width('100%').padding(16).backgroundColor(Color.White).borderRadius(17)
  }

  private dayValue(day: StepDay): string {
    const value = day.steps === null ? '无记录' : day.steps.toLocaleString() + ' 步'
    return dayLabel(day.date) + '　' + value
  }

  private visibleRecords(): StepRecord[] {
    const days = stepDays(this.records, this.range)
    if (days.length === 0) { return [] }
    return this.records.filter(record => record.date >= days[0].date)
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
      if (this.records.length === 0) {
        Text('此时段无记录').fontSize(14).fontColor(HEALTH_MUTED)
      } else if (this.showRecords) {
        ForEach(this.visibleRecords(), (record: StepRecord) => {
          Row() {
            Column({ space: 4 }) {
              Text(record.date).fontSize(14).fontColor(HEALTH_TEXT)
              Text('华为运动健康').fontSize(12).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start)
            Blank()
            Text(record.steps.toLocaleString() + ' 步').fontSize(16)
              .fontColor(HEALTH_TEXT).fontWeight(FontWeight.Medium)
          }.width('100%').padding(14).borderRadius(14).backgroundColor(Color.White)
        }, (record: StepRecord) => record.date + '|' + record.sourceId + '|' + record.steps)
      } else {
        this.stepChart(stepDays(this.records, this.range))
      }
    }.width('100%')
  }

  @Builder
  private comparisonChart(days: StepDay[], color: string, scale: number) {
    Column({ space: 10 }) {
      Text(dayLabel(days[0].date) + ' – ' + dayLabel(days[days.length - 1].date)).width('100%')
        .fontSize(14).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      DailyBars({ days, color, maximum: scale, graphHeight: 94, selected: this.compareDay,
        onSelect: (index: number) => { this.compareDay = index } })
      Text(this.dayValue(days[this.compareDay])).width('100%').fontSize(13).fontColor(HEALTH_MUTED)
    }.width('100%').padding(14).borderRadius(16).backgroundColor(Color.White)
  }

  @Builder
  private compare(current: StepDay[], previous: StepDay[]) {
    Column({ space: 14 }) {
      this.backHeader('对照查看')
      Text('步数 · 两段各 7 天').width('100%').fontSize(16).fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT)
      if (current.length > 0) {
        this.comparisonChart(current, HEALTH_ACCENT, stepScale(current.concat(previous)))
        this.comparisonChart(previous, HEALTH_PREVIOUS, stepScale(current.concat(previous)))
      }
    }.width('100%')
  }

  @Builder
  private devices() {
    Column({ space: 14 }) {
      this.backHeader('测量设备')
      DeviceSync({ openHealth: this.openHealth })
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
          this.devices()
        } else {
          this.compare(stepDays(this.records, 7), stepDays(this.records, 7, 7))
        }
      }.width('100%').constraintSize({ maxWidth: 560 }).padding({ left: 20, right: 20, top: 12, bottom: 24 })
    }.width('100%').height('100%').align(Alignment.Top).scrollBar(BarState.Off).backgroundColor(HEALTH_BACKGROUND)
  }
}
