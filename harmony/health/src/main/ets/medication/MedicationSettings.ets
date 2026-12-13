import { ConfigField, MedicationConfigRecord, ScheduledMedication } from 'liblokiworkspace.so'
import { HealthButton } from '../HealthButton'
import { HEALTH_ACCENT, HEALTH_BORDER, HEALTH_DANGER, HEALTH_DISABLED, HEALTH_MUTED, HEALTH_SHADE,
  HEALTH_TEXT } from '../HealthTrend'

interface PlanTimeGroup {
  time: string
  plans: ScheduledMedication[]
}

@Component
export struct MedicationSettings {
  @Prop schedule: ScheduledMedication[] = []
  @Prop records: MedicationConfigRecord[] = []
  @Prop emptyRecord: MedicationConfigRecord | null = null
  @Prop loadError: string = ''
  onBack: () => void = () => {}
  onSave: (name: string, fields: ConfigField[]) => Promise<void> = async () => {}
  onDelete: (name: string) => Promise<void> = async () => {}
  @State private sheet: boolean = false
  @State private fields: ConfigField[] = []
  @State private original: string = ''
  @State private busy: boolean = false
  @State private error: string = ''

  private edit(record: MedicationConfigRecord | null, time: string = ''): void {
    if (record === null) { return }
    this.original = record.name
    this.fields = record.fields.slice()
    if (time.length > 0) { this.setValue('time', time) }
    this.error = ''
    this.sheet = true
  }

  private timeGroups(): PlanTimeGroup[] {
    const groups: PlanTimeGroup[] = []
    for (const plan of this.schedule) {
      const last = groups[groups.length - 1]
      if (last?.time === plan.time) {
        last.plans.push(plan)
      } else {
        groups.push({ time: plan.time, plans: [plan] })
      }
    }
    return groups
  }

  private field(key: string): ConfigField {
    return this.fields.find(field => field.key === key)!
  }

  private setValue(key: string, value: string): void {
    this.fields = this.fields.map((field: ConfigField): ConfigField => field.key === key ?
      { key: field.key, label: field.label, kind: field.kind, value, choices: field.choices, selected: field.selected } :
      field)
  }

  private setChoice(key: string, choice: string, selected: boolean): void {
    this.fields = this.fields.map((field: ConfigField): ConfigField => field.key === key ?
      { key: field.key, label: field.label, kind: field.kind, value: field.value, choices: field.choices,
        selected: selected ? field.selected.filter(item => item !== choice).concat(choice) :
          field.selected.filter(item => item !== choice) } : field)
  }

  private async commit(remove: boolean): Promise<void> {
    if (this.busy) { return }
    this.busy = true
    this.error = ''
    try {
      if (remove) {
        await this.onDelete(this.original)
      } else {
        await this.onSave(this.original, this.fields)
      }
      this.sheet = false
    } catch (error) {
      this.error = (error as Error).message || '无法保存配置'
    } finally {
      this.busy = false
    }
  }

  private confirmDelete(): void {
    this.getUIContext().showAlertDialog({
      message: '删除 ' + this.original + ' 的服药计划？',
      primaryButton: { value: '取消', action: () => {} },
      secondaryButton: { value: '删除', action: () => { this.commit(true) } }
    })
  }

  @Builder
  private editor() {
    Column({ space: 12 }) {
      Text(this.original || '新增药品').fontSize(22).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).width('100%')
      Scroll() {
        Column({ space: 12 }) {
          ForEach(this.fields, (field: ConfigField) => {
            Column({ space: 4 }) {
              Text(field.label).fontSize(12).fontColor(HEALTH_MUTED).width('100%')
              if (field.kind === 'list') {
                Flex({ wrap: FlexWrap.Wrap }) {
                  ForEach(field.choices, (choice: string) => {
                    Row({ space: 2 }) {
                      Checkbox({ name: choice }).select(this.field(field.key).selected.includes(choice))
                        .onChange((selected: boolean) => { this.setChoice(field.key, choice, selected) })
                        .accessibilityText(choice).enabled(!this.busy)
                      Text(choice).fontSize(13).fontColor(HEALTH_TEXT).accessibilityLevel('no')
                    }.margin({ right: 6 })
                  }, (choice: string) => choice)
                }.width('100%')
              } else {
                TextInput({ text: this.field(field.key).value })
                  .type(field.kind === 'number' ? InputType.NUMBER_DECIMAL : InputType.Normal)
                  .fontSize(15).height(43).borderRadius(8).backgroundColor(HEALTH_SHADE)
                  .accessibilityText(field.label).enabled(!this.busy)
                  .onChange((value: string) => { this.setValue(field.key, value) })
              }
            }.width('100%')
          }, (field: ConfigField) => field.key)
        }.width('100%')
      }.layoutWeight(1).width('100%').align(Alignment.Top)
      if (this.error.length > 0) {
        Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      Row({ space: 8 }) {
        HealthButton({ label: '取消', text: true, disabled: this.busy, action: () => { this.sheet = false } })
        Blank()
        if (this.original.length > 0) {
          HealthButton({ label: '删除', text: true, disabled: this.busy, action: () => { this.confirmDelete() } })
        }
        HealthButton({ label: '保存', primary: true, disabled: this.busy, action: () => { this.commit(false) } })
      }.width('100%')
    }.width('100%').height('100%').padding({ left: 20, right: 20, top: 15, bottom: 20 })
  }

  @Builder
  private planRow(plan: ScheduledMedication) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 8 }) {
        Column({ space: 3 }) {
          Text(plan.name).fontSize(15).fontColor(HEALTH_TEXT).maxLines(2)
          Text(plan.weekdays.length === 0 || plan.weekdays.length === 7 ? '每天' : plan.weekdays.join('、'))
            .fontSize(11).fontColor(HEALTH_MUTED)
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        Text(plan.quantity.toString() + ' ' + plan.unit)
          .fontSize(13).fontColor(HEALTH_TEXT).constraintSize({ maxWidth: '35%' })
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_DISABLED])
          .accessibilityLevel('no')
      }.width('100%')
    }.width('100%').constraintSize({ minHeight: 50 }).backgroundColor(Color.Transparent)
      .padding({ left: 14, right: 14, top: 6, bottom: 6 })
      .onClick(() => { this.edit(this.records.find(record => record.name === plan.name) ?? null) })
  }

  @Builder
  private timeGroup(group: PlanTimeGroup) {
    Column() {
      Row() {
        Text(group.time).fontSize(20).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).layoutWeight(1)
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.plus')).fontSize(16).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
        }.width(44).height(44).padding(0).backgroundColor(Color.Transparent)
          .enabled(this.emptyRecord !== null)
          .accessibilityText('添加 ' + group.time + ' 的药品')
          .onClick(() => { this.edit(this.emptyRecord, group.time) })
      }.width('100%').padding({ left: 14 })
      ForEach(group.plans, (plan: ScheduledMedication) => {
        Divider().color(HEALTH_BORDER).opacity(0.55).margin({ left: 14, right: 14 })
        this.planRow(plan)
      }, (plan: ScheduledMedication) => plan.name)
    }.width('100%').borderRadius(10).backgroundColor(Color.White)
  }

  build() {
    Column({ space: 12 }) {
      Row({ space: 6 }) {
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(19).fontColor([HEALTH_ACCENT])
        }.width(44).height(44).padding(0).backgroundColor(Color.Transparent)
          .accessibilityText('返回').onClick(this.onBack)
        Text('服药计划').fontSize(25).fontWeight(FontWeight.Bold)
          .fontColor(HEALTH_TEXT).layoutWeight(1)
        HealthButton({ label: '新增', text: true, disabled: this.emptyRecord === null,
          action: () => { this.edit(this.emptyRecord) } })
      }.width('100%')
      if (this.loadError.length > 0) {
        Text(this.loadError).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      if (this.schedule.length === 0) {
        if (this.loadError.length === 0) {
          Text(this.emptyRecord === null ? '正在读取服药计划' : '暂无服药计划')
            .fontSize(14).fontColor(HEALTH_MUTED).width('100%').padding(14)
            .constraintSize({ minHeight: 50 }).backgroundColor(Color.White).borderRadius(10)
        }
      } else {
        ForEach(this.timeGroups(), (group: PlanTimeGroup) => {
          this.timeGroup(group)
        }, (group: PlanTimeGroup) => JSON.stringify(group))
      }
    }.width('100%').bindSheet($$this.sheet, this.editor(), {
      height: SheetSize.LARGE, backgroundColor: Color.White, showClose: false,
      onDisappear: (): void => { this.sheet = false }
    })
  }
}
