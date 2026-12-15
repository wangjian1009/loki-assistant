import { MedicationDay, MedicationPlan, MedicationRecord } from 'liblokiworkspace.so'
import { overviewDateLabel } from '../OverviewTime'
import { HEALTH_BORDER, HEALTH_DANGER, HEALTH_DISABLED, HEALTH_MUTED, HEALTH_TEXT } from '../HealthTrend'

const COMPLETE_COLOR: string = '#16785D'

interface MedicationReminderTime {
  time: string
  pending: string
  recorded: string[]
  active: boolean
}

export function dose(plan: MedicationPlan): string {
  return plan.quantity.toString() + ' ' + plan.unit
}

function medicationText(plan: MedicationPlan): string {
  return plan.name + ' ' + dose(plan)
}

@Component
export struct MedicationOverview {
  @Prop day: MedicationDay | null = null
  @Prop records: MedicationRecord[] = []
  @Prop hasPlans: boolean = false
  @Prop error: string = ''
  onHistory: () => void = () => {}
  onPlan: () => void = () => {}
  onConfirm: (date: string, time: string) => Promise<void> = async () => {}
  @State private confirming: boolean = false
  @State private saveError: string = ''

  private activeTime(): string | undefined {
    return this.day?.groups.find(group => group.pending > 0)?.time
  }

  private hasTimes(): boolean {
    return this.day !== null &&
      (this.day.groups.length > 0 || this.records.some(record => record.date === this.day?.date))
  }

  private reminderTimes(): MedicationReminderTime[] {
    const day = this.day
    if (day === null) { return [] }
    const times = new Map<string, MedicationReminderTime>()
    const activeTime = this.activeTime()
    for (const group of day.groups) {
      times.set(group.time, {
        time: group.time,
        pending: group.items.filter(item => !item.taken).map(item => medicationText(item.plan)).join('、'),
        recorded: [],
        active: group.time === activeTime
      })
    }
    for (const record of this.records) {
      if (record.date !== day.date) { continue }
      const time = record.plan.time
      const entry = times.get(time)
      if (entry) {
        entry.recorded.push(medicationText(record.plan))
      } else {
        times.set(time, { time, pending: '', recorded: [medicationText(record.plan)], active: false })
      }
    }
    return Array.from(times.values()).sort((a, b) => a.time.localeCompare(b.time))
  }

  private compactSummary(entry: MedicationReminderTime): string {
    if (entry.recorded.length === 0) { return entry.pending }
    const recorded = '已服 ' + entry.recorded.join('、')
    return entry.pending.length > 0 ? recorded + ' · 待服 ' + entry.pending : recorded
  }

  private async confirm(time: string): Promise<void> {
    if (this.confirming || this.day === null || time !== this.activeTime()) { return }
    this.confirming = true
    this.saveError = ''
    try {
      await this.onConfirm(this.day.date, time)
    } catch (error) {
      this.saveError = (error as Error).message || '无法保存服药记录'
    } finally {
      this.confirming = false
    }
  }

  @Builder
  private nextReminder(entry: MedicationReminderTime) {
    Column({ space: 4 }) {
      Row({ space: 8 }) {
        Text(entry.time).fontSize(20).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        Blank()
        Button({ type: ButtonType.Normal }) {
          Checkbox()
            .select(false).shape(CheckBoxShape.ROUNDED_SQUARE)
            .width(20).height(20).unselectedColor(HEALTH_MUTED)
            .hitTestBehavior(HitTestMode.None).accessibilityLevel('no')
        }.width(44).height(44).padding(0).backgroundColor(Color.Transparent)
          .enabled(!this.confirming)
          .accessibilityRole(AccessibilityRoleType.CHECKBOX).accessibilityChecked(false)
          .accessibilityText('确认 ' + entry.time + ' 时段服药')
          .onClick(() => { this.confirm(entry.time) })
      }.width('100%')
      Text(entry.pending).fontSize(14).fontColor(HEALTH_TEXT).width('100%')
      if (entry.recorded.length > 0) {
        Text('已服 ' + entry.recorded.join('、')).fontSize(12).fontColor(COMPLETE_COLOR).width('100%')
      }
    }.width('100%').padding({ bottom: 12 })
  }

  @Builder
  private reminderTimeline() {
    Column() {
      if (this.activeTime() === undefined) {
        Row({ space: 8 }) {
          SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(18).fontColor([COMPLETE_COLOR])
            .accessibilityLevel('no')
          Text('今日用药已完成').fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        }.width('100%').padding({ top: 12, bottom: 8 })
      }
      ForEach(this.reminderTimes(), (entry: MedicationReminderTime, index: number) => {
        if (index > 0) { Divider().color(HEALTH_BORDER).opacity(0.55) }
        if (entry.active) {
          this.nextReminder(entry)
        } else {
          Row({ space: 9 }) {
            Text(entry.time).fontSize(12).fontColor(HEALTH_MUTED).width(39)
            Text(this.compactSummary(entry))
              .fontSize(12).fontColor(entry.pending.length === 0 ? COMPLETE_COLOR : HEALTH_MUTED)
              .layoutWeight(1)
          }.width('100%').alignItems(VerticalAlign.Top).padding({ top: 8, bottom: 8 })
        }
      }, (entry: MedicationReminderTime, index: number) => JSON.stringify([index, entry]))
    }.width('100%').padding({ left: 14, right: 14 })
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
        } else if (this.hasTimes()) {
          this.reminderTimeline()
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
