import { WorkoutRecord } from 'liblokiworkspace.so'
import { HEALTH_BORDER, HEALTH_MUTED, HEALTH_SHADE, HEALTH_TEXT } from '../HealthTrend'
import { WorkoutHistoryRow } from '../WorkoutCard'
import { DETAIL, DETAIL_CONTROL_REGION } from './HealthDetailStyle'
import { WorkoutActivityTotals, WorkoutHistoryData, WorkoutMonth, WorkoutTotals,
  workoutHistoryData } from './WorkoutHistoryData'

const PAGE_SIZE: number = 20
const PRELOAD_DISTANCE: number = 160

@Component
export struct WorkoutHistory {
  @Prop @Watch('refreshHistory') records: WorkoutRecord[] = []
  @State private activities: string[] = ['']
  @State private years: string[] = ['']
  @State private activity: string = ''
  @State private year: string = ''
  @State private visibleCount: number = PAGE_SIZE
  @State private collapsed: string[] = []
  @State private history: WorkoutHistoryData = workoutHistoryData([], '', '')
  private historyRevision: number = 0

  aboutToAppear(): void {
    this.refreshHistory()
  }

  private refreshHistory(): void {
    this.activities = [''].concat(Array.from(new Set(this.records.map(record => record.activity))).sort())
    this.years = [''].concat(Array.from(new Set(this.records.map(record => record.date.slice(0, 4)))))
    const activity = this.activities.includes(this.activity) ? this.activity : ''
    const year = this.years.includes(this.year) ? this.year : ''
    if (activity !== this.activity || year !== this.year) {
      this.applyFilters(activity, year)
    } else {
      this.updateHistory()
    }
  }

  private applyFilters(activity: string, year: string): void {
    this.activity = activity
    this.year = year
    this.visibleCount = PAGE_SIZE
    this.collapsed = []
    this.updateHistory()
  }

  private updateHistory(): void {
    this.historyRevision++
    this.history = workoutHistoryData(this.records, this.activity, this.year)
  }

  private toggleMonth(month: string): void {
    this.collapsed = this.collapsed.includes(month) ?
      this.collapsed.filter(value => value !== month) : this.collapsed.concat(month)
  }

  private hours(totals: WorkoutTotals, decimals: number): string {
    return (totals.seconds / 3600).toFixed(decimals)
  }

  private calories(totals: WorkoutTotals): string {
    return totals.kilocalories === null ? '—' : Math.round(totals.kilocalories).toLocaleString()
  }

  @Builder
  private filters() {
    Row({ space: DETAIL.controlGap }) {
      Select(this.activities.map(value => ({ value: value || '所有运动' } as SelectOption)))
        .selected(this.activities.indexOf(this.activity)).value(this.activity || '所有运动')
        .font({ size: DETAIL.body, weight: FontWeight.Medium }).fontColor(HEALTH_TEXT)
        .height(DETAIL.controlHeight).borderRadius(DETAIL.controlRadius).backgroundColor(HEALTH_SHADE)
        .layoutWeight(1).responseRegion(DETAIL_CONTROL_REGION)
        .accessibilityDescription('按运动类型筛选')
        .onSelect((index: number) => { this.applyFilters(this.activities[index], this.year) })
      Select(this.years.map(value => ({ value: value ? value + '年' : '全部时间' } as SelectOption)))
        .selected(this.years.indexOf(this.year)).value(this.year ? this.year + '年' : '全部时间')
        .font({ size: DETAIL.body, weight: FontWeight.Medium }).fontColor(HEALTH_TEXT)
        .height(DETAIL.controlHeight).borderRadius(DETAIL.controlRadius).backgroundColor(HEALTH_SHADE)
        .layoutWeight(1).responseRegion(DETAIL_CONTROL_REGION)
        .accessibilityDescription('按年份筛选')
        .onSelect((index: number) => { this.applyFilters(this.activity, this.years[index]) })
    }.width('100%')
  }

  @Builder
  private figure(label: string, value: string, size: number) {
    Column({ space: 4 }) {
      Text(value).fontSize(size).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
      Text(label).fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
    }.alignItems(HorizontalAlign.Start)
  }

  @Builder
  private overview(totals: WorkoutTotals) {
    Column({ space: DETAIL.controlGap }) {
      Text('运动总览').fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
      this.figure('时长（小时）', this.hours(totals, 2), DETAIL.primaryValue)
      Row({ space: DETAIL.sectionGap }) {
        Column() {
          this.figure('次数', totals.count.toLocaleString(), DETAIL.value)
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Divider().vertical(true).height(28).color(HEALTH_BORDER)
        Column() {
          this.figure('总消耗（千卡）', this.calories(totals), DETAIL.value)
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      }.width('100%')
    }.width('100%').padding(DETAIL.cardInset).alignItems(HorizontalAlign.Start)
      .backgroundColor(Color.White).borderRadius(DETAIL.cardRadius)
  }

  @Builder
  private monthHeader(group: WorkoutMonth) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: DETAIL.controlGap }) {
        Column({ space: 4 }) {
          Text(group.month.slice(0, 4) + '年' + Number(group.month.slice(5)).toString() + '月')
            .fontSize(DETAIL.section).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          Text('时长 ' + this.hours(group.totals, 1) + ' 小时　运动次数 ' + group.totals.count.toLocaleString())
            .fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
          Text('总消耗 ' + this.calories(group.totals) + ' 千卡').fontSize(DETAIL.metadata).fontColor(HEALTH_MUTED)
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Stack() {
          SymbolGlyph(this.collapsed.includes(group.month) ? $r('sys.symbol.chevron_down') :
            $r('sys.symbol.chevron_up')).fontSize(DETAIL.glyph).fontColor([HEALTH_MUTED]).accessibilityLevel('no')
        }.width(DETAIL.controlHeight).height(DETAIL.controlHeight)
          .borderRadius(DETAIL.controlRadius).backgroundColor(HEALTH_SHADE)
      }.width('100%')
    }.width('100%').padding({ left: DETAIL.cardInset, right: DETAIL.cardInset, top: 4, bottom: 4 })
      .backgroundColor(Color.Transparent)
      .accessibilityDescription(this.collapsed.includes(group.month) ? '展开月度记录' : '折叠月度记录')
      .onClick(() => { this.toggleMonth(group.month) })
  }

  @Builder
  private activitySummary(activities: WorkoutActivityTotals[]) {
    Flex({ wrap: FlexWrap.Wrap }) {
      ForEach(activities, (item: WorkoutActivityTotals) => {
        Column() {
          if (item.totals.kilometers > 0) {
            this.figure(item.activity + '（公里）', item.totals.kilometers.toFixed(2), DETAIL.value)
          } else {
            this.figure(item.activity + '（小时）', this.hours(item.totals, 1), DETAIL.value)
          }
        }.width('50%').padding({ top: 6, bottom: 6, right: 8 }).alignItems(HorizontalAlign.Start)
      }, (item: WorkoutActivityTotals) => item.activity)
    }.width('100%').padding({ left: DETAIL.cardInset, right: DETAIL.cardInset, top: 6, bottom: 6 })
      .backgroundColor(Color.White).borderRadius(DETAIL.cardRadius)
  }

  @Builder
  private month(group: WorkoutMonth) {
    Column({ space: DETAIL.controlGap }) {
      this.monthHeader(group)
      if (!this.collapsed.includes(group.month)) {
        this.activitySummary(group.activities)
        Column() {
          ForEach(group.records.slice(0, this.visibleCount - group.offset), (record: WorkoutRecord, index: number) => {
            if (index > 0) {
              Divider().color(HEALTH_BORDER)
                .margin({ left: DETAIL.cardInset + DETAIL.workoutIcon + DETAIL.controlGap, right: DETAIL.cardInset })
            }
            WorkoutHistoryRow({ record })
          }, (record: WorkoutRecord) => record.date + '|' + record.startTime + '|' + record.source)
        }.width('100%').backgroundColor(Color.White).borderRadius(DETAIL.cardRadius)
      }
    }.width('100%')
  }

  @Builder
  private recordsList() {
    Stack({ alignContent: Alignment.Bottom }) {
      Column({ space: DETAIL.sectionGap }) {
        ForEach(this.history.months.filter(group => group.offset < this.visibleCount), (group: WorkoutMonth) => {
          this.month(group)
        }, (group: WorkoutMonth) => this.historyRevision.toString() + '|' + group.month)
      }.width('100%')
      if (this.visibleCount < this.history.totals.count) {
        // 每批重新监听列表末尾，折叠月份后即使末尾仍可见也能继续加载。
        ForEach([this.visibleCount], (limit: number) => {
          Blank().width('100%').height(PRELOAD_DISTANCE).hitTestBehavior(HitTestMode.None)
            .accessibilityLevel('no')
            .onVisibleAreaChange([0.01], (visible: boolean) => {
              if (visible && limit === this.visibleCount && limit < this.history.totals.count) {
                this.visibleCount = Math.min(limit + PAGE_SIZE, this.history.totals.count)
              }
            })
        }, (limit: number) => this.historyRevision.toString() + '|' + limit.toString())
      }
    }.width('100%')
  }

  build() {
    Column({ space: DETAIL.sectionGap }) {
      this.filters()
      this.overview(this.history.totals)
      if (this.history.totals.count === 0) {
        Text('没有符合条件的运动记录').fontSize(DETAIL.body).fontColor(HEALTH_MUTED).padding(DETAIL.cardInset)
      } else {
        this.recordsList()
      }
    }.width('100%')
  }
}
