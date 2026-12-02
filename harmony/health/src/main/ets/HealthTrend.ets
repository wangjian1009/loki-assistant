import { dayLabel, StepDay } from './HealthSteps'

export const HEALTH_BACKGROUND: string = '#EDF3EF'
export const HEALTH_TEXT: string = '#172F2B'
export const HEALTH_MUTED: string = '#506B63'
export const HEALTH_ACCENT: string = '#185348'
export const HEALTH_BORDER: string = '#DCE8E1'
export const HEALTH_FILL: string = '#E0F0E7'
export const HEALTH_PREVIOUS: string = '#75A192'
export const HEALTH_BAR: string = '#679880'
// 控件描边：按钮、输入框，比卡片边框深一档
export const HEALTH_OUTLINE: string = '#CFE1D7'
// 次级底：禁用输入、空态、进行中的按钮
export const HEALTH_SHADE: string = '#E4ECE8'
// 禁用态的文字与图标
export const HEALTH_DISABLED: string = '#A9BCB4'
// 错误与失败提示
export const HEALTH_DANGER: string = '#B4453A'

@Component
export struct DailyBars {
  @Prop days: StepDay[] = []
  @Prop maximum: number = 1
  @Prop graphHeight: number = 34
  @Prop compact: boolean = false
  @Prop selected: number = -1
  @Prop color: string = HEALTH_BAR
  onSelect?: (index: number) => void

  private label(day: StepDay): string {
    const value = day.steps === null ? '无记录' : day.steps.toLocaleString() + ' 步'
    return dayLabel(day.date) + '，' + value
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
        .fill(HEALTH_ACCENT).accessibilityLevel('no')
    } else if (day.steps !== null) {
      Rect().width(this.compact ? '58%' : '70%')
        .height(Math.max(3, day.steps / this.maximum * (this.graphHeight - 3)))
        .radius(this.compact ? 2 : 3).fill(
          this.selected === index || (this.compact && index === this.days.length - 1) ? HEALTH_ACCENT : this.color
        ).accessibilityLevel('no')
    }
  }
}
