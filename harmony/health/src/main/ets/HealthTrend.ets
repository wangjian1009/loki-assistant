import { dayLabel, StepDay } from './HealthSteps'
import { MetricStatus } from './details/MetricMeta'
import { ChartColumn } from './details/MetricPeriod'

// 配色对齐 Apple「健康」与 iOS 浅色系统色板：
// 页面底 systemGroupedBackground，卡片白底无边框，交互元素 systemBlue。
export const HEALTH_BACKGROUND: string = '#F2F2F7'
export const HEALTH_TEXT: string = '#000000'
export const HEALTH_MUTED: string = '#8E8E93'
export const HEALTH_ACCENT: string = '#007AFF'
export const HEALTH_BORDER: string = '#C6C6C8'
// 浅色 tint（systemBlue 12%）：选中态按钮、次级按钮底
export const HEALTH_FILL: string = '#E5F1FF'
// 对照图上一周期柱色 systemGray3
export const HEALTH_PREVIOUS: string = '#C7C7CC'
// 步数柱渐变两端：对齐 Apple 健康步数图的蓝→紫渐变
export const HEALTH_BAR: string = '#007AFF'
export const HEALTH_BAR_TOP: string = '#AF52DE'
// 选中日期的柱色 systemIndigo
export const HEALTH_BAR_SELECTED: string = '#5856D6'
// 次级底：搜索框、卡片内小标签、禁用按钮
export const HEALTH_SHADE: string = '#E5E5EA'
// 禁用态与披露箭头的文字、图标 systemGray3
export const HEALTH_DISABLED: string = '#C7C7CC'
// 错误与失败提示 systemRed
export const HEALTH_DANGER: string = '#FF3B30'
// 状态色系独立于强调色：绿色只表示动作与品牌，不表示「正常」，
// 阈值判断（偏高／正常／偏低）专用以下三色（docs 视觉规范）
export const HEALTH_HIGH: string = '#FF3B30'   // systemRed 偏高
export const HEALTH_NORMAL: string = '#00C7BE' // systemTeal 正常
export const HEALTH_LOW: string = '#FF9500'    // systemOrange 偏低

/** 状态色；无阈值（undefined）时退到次文字色 */
export function healthStatusColor(status: MetricStatus | undefined): string {
  if (status === MetricStatus.High) { return HEALTH_HIGH }
  if (status === MetricStatus.Low) { return HEALTH_LOW }
  if (status === MetricStatus.Normal) { return HEALTH_NORMAL }
  return HEALTH_MUTED
}

/** 状态标签浅底：状态色约 10% 透明度；ArkUI 八位十六进制为 #AARRGGBB，透明度位在前 */
export function healthStatusFill(status: MetricStatus | undefined): string {
  return '#1A' + healthStatusColor(status).slice(1)
}

@Component
export struct DailyBars {
  @Prop days: StepDay[] = []
  @Prop maximum: number = 1
  @Prop graphHeight: number = 34
  @Prop compact: boolean = false
  @Prop selected: number = -1
  @Prop color: string = HEALTH_BAR
  /** 柱体使用蓝→紫渐变，对齐 Apple 健康的步数图表 */
  @Prop gradient: boolean = false
  onSelect?: (index: number) => void

  private label(day: StepDay): string {
    const value = day.steps === null ? '无记录' : day.steps.toLocaleString() + ' 步'
    return dayLabel(day.date) + '，' + value
  }

  /** 选中或紧凑模式末日的柱体高亮 */
  private highlighted(index: number): boolean {
    return this.selected === index || (this.compact && index === this.days.length - 1)
  }

  /** 柱体渐变两端色：高亮与纯色图上下同色，渐变图蓝在下紫在上 */
  private barColors(index: number): Array<[ResourceColor, number]> {
    if (this.highlighted(index)) { return [[HEALTH_BAR_SELECTED, 0], [HEALTH_BAR_SELECTED, 1]] }
    if (this.gradient) { return [[HEALTH_BAR, 0], [HEALTH_BAR_TOP, 1]] }
    return [[this.color, 0], [this.color, 1]]
  }

  build() {
    Stack({ alignContent: Alignment.Bottom }) {
      Divider().color(HEALTH_BORDER).strokeWidth(1).width('100%')
      Row({ space: this.compact ? 5 : 2 }) {
        if (this.compact) {
          ForEach(this.days, (day: StepDay, index: number) => {
            Column() {
              this.bar(day, index)
            }.layoutWeight(1).height('100%').justifyContent(FlexAlign.End)
          }, (day: StepDay) => day.date + '|' + day.steps)
        } else {
          ForEach(this.days, (day: StepDay, index: number) => {
            Button({ type: ButtonType.Normal }) {
              Column() {
                this.bar(day, index)
              }.width('100%').height('100%').justifyContent(FlexAlign.End)
            }.layoutWeight(1).height('100%').padding(0).backgroundColor(Color.Transparent)
              .accessibilityText(this.label(day))
              .onClick(() => { this.onSelect?.(index) })
          }, (day: StepDay) => day.date + '|' + day.steps)
        }
      }.width('100%').height('100%').alignItems(VerticalAlign.Bottom)
    }.width('100%').height(this.graphHeight)
  }

  @Builder
  private bar(day: StepDay, index: number) {
    if (day.steps === 0) {
      Circle().width(this.compact ? 5 : 6).height(this.compact ? 5 : 6)
        .fill(this.color).accessibilityLevel('no')
    } else if (day.steps !== null) {
      Column()
        .width(this.compact ? '58%' : '70%')
        .height(Math.max(3, day.steps / this.maximum * (this.graphHeight - 3)))
        .borderRadius(this.compact ? 2 : 3)
        .linearGradient({ angle: 0, colors: this.barColors(index) })
        .accessibilityLevel('no')
    }
  }
}

const POINT_AXIS_WIDTH: number = 40
const POINT_AXIS_LABEL_HEIGHT: number = 16
const POINT_GRID_INSET: number = POINT_AXIS_LABEL_HEIGHT / 2
const POINT_GRID_TICKS: number[] = [4, 3, 2, 1, 0]

/** 状态散点图的水平网格线和散点共用从 0 到 maximum 的纵轴。 */
@Component
export struct PointChart {
  @Prop columns: ChartColumn[] = []
  @Prop maximum: number = 1
  @Prop graphHeight: number = 132
  @Prop selected: number = -1
  onSelect?: (index: number) => void

  /** 列多时缩小点径，保证点不重叠 */
  private pointSize(): number {
    return this.columns.length > 16 ? 5 : 7
  }

  /** 底部边距扣除半个点径，使点中心与同值网格线对齐。 */
  private pointBottom(value: number): number {
    return POINT_GRID_INSET + value / this.maximum * (this.graphHeight - 2 * POINT_GRID_INSET)
      - this.pointSize() / 2
  }

  private label(column: ChartColumn): string {
    const value = column.value === null ? '无记录' : column.value.toString()
    return column.label + '，' + value
  }

  @Builder
  private grid() {
    Stack({ alignContent: Alignment.TopStart }) {
      ForEach(POINT_GRID_TICKS, (tick: number, index: number) => {
        Row({ space: 6 }) {
          Text(Number((this.maximum * tick / 4).toPrecision(6)).toString())
            .fontSize(11).fontColor(HEALTH_MUTED).textAlign(TextAlign.End)
            .width(POINT_AXIS_WIDTH - 6).maxLines(1)
          Divider().color(tick === 0 ? HEALTH_BORDER : HEALTH_SHADE).strokeWidth(1).layoutWeight(1)
        }.width('100%').height(POINT_AXIS_LABEL_HEIGHT)
          .position({ x: 0, y: (this.graphHeight - 2 * POINT_GRID_INSET) * index / 4 })
      }, (tick: number) => tick.toString())
    }.width('100%').height('100%').hitTestBehavior(HitTestMode.None).accessibilityLevel('no-hide-descendants')
  }

  build() {
    Stack({ alignContent: Alignment.Bottom }) {
      this.grid()
      Row({ space: 2 }) {
        ForEach(this.columns, (column: ChartColumn, index: number) => {
          Button({ type: ButtonType.Normal }) {
            Stack({ alignContent: Alignment.Bottom }) {
              if (this.selected === index) {
                Column().width('100%').height('100%').borderRadius(4)
                  .backgroundColor(HEALTH_SHADE).opacity(0.55).accessibilityLevel('no')
              }
              if (column.value !== null) {
                Circle().width(this.pointSize()).height(this.pointSize())
                  .fill(healthStatusColor(column.status))
                  .margin({ bottom: this.pointBottom(column.value) })
                  .accessibilityLevel('no')
              }
            }.width('100%').height('100%')
          }.layoutWeight(1).height('100%').padding(0).backgroundColor(Color.Transparent)
            .accessibilityText(this.label(column))
            .onClick(() => { this.onSelect?.(index) })
        }, (column: ChartColumn) => column.key + '|' + column.value)
      }.width('100%').height('100%').padding({ left: POINT_AXIS_WIDTH })
    }.width('100%').height(this.graphHeight)
  }
}
