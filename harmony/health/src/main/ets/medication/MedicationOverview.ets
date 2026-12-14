import { MedicationDay, MedicationGroup, MedicationItem, MedicationPlan, MedicationRecord } from 'liblokiworkspace.so'
import { overviewDateLabel } from '../OverviewTime'
import { HEALTH_BORDER, HEALTH_DANGER, HEALTH_DISABLED, HEALTH_MUTED, HEALTH_TEXT } from '../HealthTrend'

const COMPLETE_COLOR: string = '#16785D'

export function dose(plan: MedicationPlan): string {
  return plan.quantity.toString() + ' ' + plan.unit
}

@Component
export struct MedicationOverview {
  @Prop day: MedicationDay | null = null
  @Prop hasPlans: boolean = false
  @Prop error: string = ''
  onHistory: () => void = () => {}
  onPlan: () => void = () => {}
  onConfirm: (date: string, plan: MedicationPlan) => Promise<void> = async () => {}
  @State private saveError: string = ''

  private activeGroup(): MedicationGroup | undefined {
    return this.day?.groups.find(group => group.pending > 0)
  }

  private otherGroups(): MedicationGroup[] {
    const active = this.activeGroup()
    return this.day?.groups.filter(group => group.time !== active?.time) ?? []
  }

  private activeStatus(): string {
    const group = this.activeGroup()
    if (group === undefined) { return '' }
    const total = group.items.length
    return group.pending === total ? '待服 ' + group.pending.toString() + ' 项' :
      '已服 ' + (total - group.pending).toString() + '/' + total.toString() + ' 项'
  }

  private total(): number {
    return this.day?.groups.reduce((sum, group) => sum + group.items.length, 0) ?? 0
  }

  private async confirm(item: MedicationItem): Promise<void> {
    if (item.taken || this.day === null) { return }
    this.saveError = ''
    try {
      await this.onConfirm(this.day.date, item.plan)
    } catch (error) {
      this.saveError = (error as Error).message || '无法保存服药记录'
    }
  }

  @Builder
  private planRow(item: MedicationItem) {
    Row({ space: 8 }) {
      Text(item.plan.name).fontSize(14).fontColor(HEALTH_TEXT).layoutWeight(1)
      Text(dose(item.plan)).fontSize(13).fontColor(HEALTH_TEXT).constraintSize({ maxWidth: '35%' })
      Button({ type: ButtonType.Normal }) {
        Checkbox()
          .select(item.taken).shape(CheckBoxShape.ROUNDED_SQUARE)
          .width(20).height(20)
          .selectedColor(COMPLETE_COLOR).unselectedColor(HEALTH_MUTED)
          .hitTestBehavior(HitTestMode.None).accessibilityLevel('no')
      }.width(44).height(44).padding(0).margin({ right: -12 }).backgroundColor(Color.Transparent)
        .stateEffect(!item.taken)
        .accessibilityRole(AccessibilityRoleType.CHECKBOX).accessibilityChecked(item.taken)
        .accessibilityText(item.plan.name + ' ' + dose(item.plan))
        .onClick(() => { this.confirm(item) })
    }.width('100%').constraintSize({ minHeight: 44 })
  }

  @Builder
  private groupContent() {
    Column() {
      Row({ space: 8 }) {
        Text(this.activeGroup()?.time ?? '').fontSize(20).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Text(this.activeStatus()).fontSize(12).fontColor(HEALTH_MUTED)
      }.width('100%').height(44)
      ForEach(this.activeGroup()?.items ?? [], (item: MedicationItem) => {
        Divider().color(HEALTH_BORDER).opacity(0.55)
        this.planRow(item)
      }, (item: MedicationItem) => JSON.stringify([item.plan.time, item.plan.name, item.taken, dose(item.plan)]))
      if (this.otherGroups().length > 0) {
        Divider().color(HEALTH_BORDER).opacity(0.55)
        ForEach(this.otherGroups(), (other: MedicationGroup) => {
          Row({ space: 9 }) {
            Text(other.time).fontSize(12).fontColor(HEALTH_MUTED)
            if (other.pending === 0) {
              Text(other.items.length.toString() + ' 项已记录').fontSize(12).fontColor(COMPLETE_COLOR)
            } else {
              Text(other.items.map(item => item.plan.name).join('、')).fontSize(12).fontColor(HEALTH_MUTED)
                .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
            }
          }.width('100%').padding({ top: 4, bottom: 4 })
        }, (other: MedicationGroup) => other.time + '|' + other.pending.toString() + '|' +
          other.items.map(item => item.plan.name).join('、'))
      }
    }.width('100%').padding({ left: 14, right: 14 })
      .alignItems(HorizontalAlign.Start)
  }

  @Builder
  private chevron() {
    SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_DISABLED])
      .accessibilityLevel('no')
  }

  build() {
    Column() {
      Button({ type: ButtonType.Normal }) {
        Row() {
          Text('用药提醒').layoutWeight(1).fontSize(13).fontColor(HEALTH_MUTED)
          this.chevron()
        }.width('100%')
      }.width('100%').height(44).padding({ left: 2, right: 14 }).backgroundColor(Color.Transparent)
        .accessibilityText('用药提醒，查看服药记录').onClick(this.onHistory)
      Column() {
        if (this.error.length > 0) {
          Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%').padding(14)
        } else if (this.activeGroup() !== undefined) {
          this.groupContent()
        } else if (this.total() > 0) {
          Row({ space: 9 }) {
            SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(20).fontColor([COMPLETE_COLOR])
              .accessibilityLevel('no')
            Column({ space: 3 }) {
              Text('今日用药已完成').fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
              Text((this.day?.groups.length ?? 0).toString() + ' 个时段 · ' + this.total().toString() + ' 项已记录')
                .fontSize(12).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start).layoutWeight(1)
          }.width('100%').padding(14)
        } else {
          Text(this.day === null ? '正在读取用药提醒' : (this.hasPlans ? '今日无用药安排' : '暂无服药计划'))
            .fontSize(14).fontColor(HEALTH_MUTED).width('100%').padding(14)
        }
        if (this.saveError.length > 0) {
          Text(this.saveError).fontSize(13).fontColor(HEALTH_DANGER).width('100%').padding(14)
        }
        Divider().color(HEALTH_BORDER).opacity(0.55).margin({ left: 14, right: 14 })
        Button({ type: ButtonType.Normal }) {
          Row() {
            Text('服药计划').layoutWeight(1).fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
            this.chevron()
          }.width('100%')
        }.width('100%').height(44).padding({ left: 14, right: 14 }).backgroundColor(Color.Transparent)
          .accessibilityText('服药计划').onClick(this.onPlan)
      }.width('100%').borderRadius(10).backgroundColor(Color.White)
    }.width('100%')
  }
}

interface MedicationHistoryTime {
  time: string
  records: MedicationRecord[]
}

interface MedicationHistoryDay {
  date: string
  times: MedicationHistoryTime[]
}

@Component
export struct MedicationHistory {
  @Prop records: MedicationRecord[] = []
  @Prop today: string = ''
  @Prop error: string = ''

  private days(): MedicationHistoryDay[] {
    const dates = new Map<string, Map<string, MedicationRecord[]>>()
    for (const record of this.records) {
      let times = dates.get(record.date)
      if (times === undefined) {
        times = new Map<string, MedicationRecord[]>()
        dates.set(record.date, times)
      }
      const records = times.get(record.plan.time)
      if (records === undefined) {
        times.set(record.plan.time, [record])
      } else {
        records.push(record)
      }
    }
    return Array.from(dates.keys()).sort().reverse().map((date: string): MedicationHistoryDay => {
      const times = dates.get(date)!
      return {
        date,
        times: Array.from(times.keys()).sort().reverse().map((time: string): MedicationHistoryTime => {
          return { time, records: times.get(time)! }
        })
      }
    })
  }

  private dateTitle(date: string): string {
    const label = overviewDateLabel(date, this.today)
    return label === '今天' || label === '昨天' ? label + ' · ' + date : date
  }

  @Builder
  private historyRow(time: string, name: string, amount: string, header: boolean = false) {
    Row({ space: 8 }) {
      Text(time).width(68).fontSize(header ? 12 : 14).fontColor(header ? HEALTH_MUTED : HEALTH_TEXT)
      Text(name).layoutWeight(1).fontSize(header ? 12 : 14).fontColor(header ? HEALTH_MUTED : HEALTH_TEXT)
      Text(amount).width('26%').textAlign(TextAlign.End)
        .fontSize(header ? 12 : 14).fontColor(header ? HEALTH_MUTED : HEALTH_TEXT)
    }.width('100%').padding({ top: header ? 2 : 5, bottom: 5 })
  }

  @Builder
  private timeCard(group: MedicationHistoryTime) {
    Column() {
      Text('计划 ' + group.time).width('100%').fontSize(16)
        .fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
      this.historyRow('实际服药', '药品', '数量', true)
      ForEach(group.records, (record: MedicationRecord) => {
        Divider().color(HEALTH_BORDER).opacity(0.5)
        this.historyRow(record.takenTime.substring(0, 5), record.plan.name, dose(record.plan))
      }, (record: MedicationRecord) => JSON.stringify([
        record.plan.device, record.plan.compartment, record.plan.name
      ]))
    }.width('100%').padding({ left: 12, right: 12, top: 8, bottom: 2 })
      .borderRadius(10).backgroundColor(Color.White)
  }

  build() {
    Column({ space: 16 }) {
      if (this.error.length > 0 || this.records.length === 0) {
        Text(this.error.length > 0 ? this.error : '暂无服药记录')
          .fontSize(14).fontColor(HEALTH_MUTED).width('100%').padding(14)
      } else {
        ForEach(this.days(), (day: MedicationHistoryDay) => {
          Column({ space: 8 }) {
            Text(this.dateTitle(day.date)).fontSize(14).fontWeight(FontWeight.Medium)
              .fontColor(HEALTH_MUTED).width('100%').padding({ left: 2 })
            ForEach(day.times, (group: MedicationHistoryTime) => {
              this.timeCard(group)
            }, (group: MedicationHistoryTime) => group.time)
          }.width('100%')
        }, (day: MedicationHistoryDay) => JSON.stringify(day))
      }
    }.width('100%')
  }
}
