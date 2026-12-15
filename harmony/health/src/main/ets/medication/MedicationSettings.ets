import { ConfigField, MedicationConfigRecord } from 'liblokiworkspace.so'
import { HealthButton } from '../HealthButton'
import { HEALTH_ACCENT, HEALTH_BORDER, HEALTH_DANGER, HEALTH_DISABLED, HEALTH_MUTED, HEALTH_SHADE,
  HEALTH_TEXT } from '../HealthTrend'

interface MedicationTimeGroup {
  time: string
  records: MedicationConfigRecord[]
}

interface TimeDraft {
  id: number
  record: MedicationConfigRecord
}

function fieldValue(record: MedicationConfigRecord, key: string): string {
  return record.fields.find(field => field.key === key)?.value ?? ''
}

@Component
export struct MedicationSettings {
  @Prop records: MedicationConfigRecord[] = []
  @Prop emptyRecord: MedicationConfigRecord | null = null
  @Prop loadError: string = ''
  onBack: () => void = () => {}
  onSave: (original: MedicationConfigRecord[], records: MedicationConfigRecord[]) => Promise<void> =
    async () => {}
  @State private sheet: boolean = false
  @State private original: MedicationConfigRecord[] = []
  @State private originalName: string = ''
  @State private name: string = ''
  @State private drafts: TimeDraft[] = []
  @State private activeDraft: number = -1
  @State private choosingMedication: boolean = false
  @State private busy: boolean = false
  @State private error: string = ''
  private nextDraft: number = 0

  private timeGroups(): MedicationTimeGroup[] {
    const groups = new Map<string, MedicationTimeGroup>()
    for (const record of this.records) {
      const time = fieldValue(record, 'time')
      const group = groups.get(time)
      if (group) {
        group.records.push(record)
      } else {
        groups.set(time, { time, records: [record] })
      }
    }
    return Array.from(groups.values()).sort((a, b) => a.time.localeCompare(b.time))
  }

  private openEditor(name: string = ''): void {
    if (this.emptyRecord === null) { return }
    this.original = this.records.slice()
    const records = this.original.filter(record => record.name === name)
    this.originalName = name
    this.name = name
    this.drafts = records.map((record: MedicationConfigRecord): TimeDraft => ({ id: this.nextDraft++, record }))
    this.activeDraft = -1
    this.choosingMedication = records.length === 0
    this.error = ''
    this.sheet = true
  }

  private chooseMedication(): void {
    this.name = this.name.trim()
    if (this.records.some(record => record.name === this.name)) {
      this.openEditor(this.name)
      return
    }
    this.choosingMedication = false
    if (this.drafts.length === 0) { this.addTime() }
  }

  private addTime(): void {
    if (this.emptyRecord === null) { return }
    const draft: TimeDraft = { id: this.nextDraft++, record: this.emptyRecord }
    this.drafts = this.drafts.concat(draft)
    this.activeDraft = draft.id
    this.error = ''
  }

  private setField(id: number, key: string, value: string, selected: string[]): void {
    this.drafts = this.drafts.map((draft: TimeDraft): TimeDraft => {
      if (draft.id !== id) { return draft }
      const fields = draft.record.fields.map((field: ConfigField): ConfigField => field.key === key ?
        { key, label: field.label, kind: field.kind, value, selected, choices: field.choices } : field)
      return { id, record: { name: draft.record.name, fields } }
    })
    this.error = ''
  }

  private setChoice(id: number, field: ConfigField, choice: string, selected: boolean): void {
    const current = this.drafts.find(draft => draft.id === id)?.record.fields.find(item => item.key === field.key)
    const choices = current?.selected.filter(item => item !== choice) ?? []
    this.setField(id, field.key, field.value, selected ? choices.concat(choice) : choices)
  }

  private async commit(remove: boolean): Promise<void> {
    if (this.busy) { return }
    this.busy = true
    this.error = ''
    try {
      const remaining = this.original.filter(record => record.name !== this.originalName)
      const edited = remove ? [] : this.drafts.map((draft: TimeDraft): MedicationConfigRecord => ({
        name: this.name, fields: draft.record.fields
      }))
      await this.onSave(this.original, remaining.concat(edited))
      this.sheet = false
    } catch (error) {
      this.error = (error as Error).message || '无法保存配置'
    } finally {
      this.busy = false
    }
  }

  private confirmDelete(): void {
    this.getUIContext().showAlertDialog({
      message: '删除 ' + this.originalName + ' 的全部服药时间？',
      primaryButton: { value: '取消', action: () => {} },
      secondaryButton: { value: '删除', action: () => { this.commit(true) } }
    })
  }

  private scheduleDetails(record: MedicationConfigRecord): string {
    const days = record.fields.find(field => field.key === 'weekdays')?.selected ?? []
    const dose = fieldValue(record, 'quantity') + ' ' + fieldValue(record, 'unit')
    return [days.length === 0 || days.length === 7 ? '每天' : days.join('、'), dose.trim()]
      .filter(value => value.length > 0).join(' · ')
  }

  private timeSummary(record: MedicationConfigRecord): string {
    const time = fieldValue(record, 'time')
    return time.length === 0 ? '设置时间' : time + ' · ' + this.scheduleDetails(record)
  }

  @Builder
  private editField(draft: TimeDraft, field: ConfigField) {
    Column({ space: 4 }) {
      Text(field.label).fontSize(12).fontColor(HEALTH_MUTED).width('100%')
      if (field.kind === 'list') {
        Flex({ wrap: FlexWrap.Wrap }) {
          ForEach(field.choices, (choice: string) => {
            Row({ space: 2 }) {
              Checkbox({ name: choice })
                .select(this.drafts.find(item => item.id === draft.id)?.record.fields
                  .find(item => item.key === field.key)?.selected.includes(choice) ?? false)
                .onChange((selected: boolean) => { this.setChoice(draft.id, field, choice, selected) })
                .accessibilityText(choice).enabled(!this.busy)
              Text(choice).fontSize(13).fontColor(HEALTH_TEXT).accessibilityLevel('no')
            }.margin({ right: 6 })
          }, (choice: string) => choice)
        }.width('100%')
      } else {
        TextInput({ text: this.drafts.find(item => item.id === draft.id)?.record.fields
          .find(item => item.key === field.key)?.value ?? '', placeholder: field.key === 'time' ? 'HH:mm' : '' })
          .type(field.kind === 'number' ? InputType.NUMBER_DECIMAL : InputType.Normal)
          .fontSize(15).height(43).borderRadius(8).backgroundColor(HEALTH_SHADE)
          .accessibilityText(field.label).enabled(!this.busy)
          .onChange((value: string) => { this.setField(draft.id, field.key, value, field.selected) })
      }
    }.width('100%')
  }

  @Builder
  private draftRow(draft: TimeDraft) {
    Column({ space: 4 }) {
      Row() {
        Button({ type: ButtonType.Normal }) {
          Row({ space: 6 }) {
            Text(this.timeSummary(this.drafts.find(item => item.id === draft.id)?.record ?? draft.record))
              .fontSize(14).fontColor(HEALTH_TEXT).layoutWeight(1)
            if (this.activeDraft === draft.id) {
              SymbolGlyph($r('sys.symbol.chevron_up')).fontSize(13).fontColor([HEALTH_DISABLED])
                .accessibilityLevel('no')
            } else {
              SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(13).fontColor([HEALTH_DISABLED])
                .accessibilityLevel('no')
            }
          }.width('100%')
        }.layoutWeight(1).constraintSize({ minHeight: 44 }).backgroundColor(HEALTH_SHADE)
          .padding({ left: 10, right: 10 }).borderRadius(8).enabled(!this.busy)
          .onClick(() => { this.activeDraft = this.activeDraft === draft.id ? -1 : draft.id })
        if (this.drafts.length > 1) {
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.xmark')).fontSize(14).fontColor([HEALTH_MUTED]).accessibilityLevel('no')
          }.width(44).height(44).padding(0).backgroundColor(Color.Transparent)
            .accessibilityText('移除服药时间').enabled(!this.busy)
            .onClick(() => {
              this.drafts = this.drafts.filter(item => item.id !== draft.id)
              this.error = ''
            })
        }
      }.width('100%')
      if (this.activeDraft === draft.id) {
        Column({ space: 10 }) {
          ForEach(draft.record.fields, (field: ConfigField) => {
            if (field.key !== 'name') { this.editField(draft, field) }
          }, (field: ConfigField) => field.key)
        }.width('100%').padding({ top: 6, bottom: 8 })
      }
    }.width('100%')
  }

  @Builder
  private editor() {
    Column({ space: 12 }) {
      Text(this.choosingMedication ? '确定药品' : (this.originalName || this.name))
        .fontSize(22).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).width('100%')
      Scroll() {
        Column({ space: 12 }) {
          if (this.choosingMedication || this.originalName.length > 0) {
            Column({ space: 4 }) {
              Text('药品名称').fontSize(12).fontColor(HEALTH_MUTED).width('100%')
              TextInput({ text: this.name }).fontSize(15).height(43).borderRadius(8).backgroundColor(HEALTH_SHADE)
                .accessibilityText('药品名称').enabled(!this.busy)
                .onChange((value: string) => { this.name = value; this.error = '' })
            }.width('100%')
          }
          if (!this.choosingMedication) {
            Row() {
              Text('服药时间').fontSize(12).fontColor(HEALTH_MUTED).layoutWeight(1)
              HealthButton({ label: '添加时间', text: true, disabled: this.busy, action: () => { this.addTime() } })
            }.width('100%')
            ForEach(this.drafts, (draft: TimeDraft) => { this.draftRow(draft) }, (draft: TimeDraft) => String(draft.id))
          }
        }.width('100%')
      }.layoutWeight(1).width('100%').align(Alignment.Top)
      if (this.error.length > 0) {
        Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      Row({ space: 8 }) {
        if (!this.choosingMedication && this.originalName.length === 0) {
          HealthButton({ label: '上一步', text: true, disabled: this.busy, action: () => {
            this.error = ''
            this.choosingMedication = true
          } })
        } else {
          HealthButton({ label: '取消', text: true, disabled: this.busy, action: () => { this.sheet = false } })
        }
        Blank()
        if (this.originalName.length > 0) {
          HealthButton({ label: '删除', text: true, disabled: this.busy, action: () => { this.confirmDelete() } })
        }
        if (this.choosingMedication) {
          HealthButton({ label: '下一步', primary: true, disabled: this.name.trim().length === 0,
            action: () => { this.chooseMedication() } })
        } else {
          HealthButton({ label: '保存', primary: true, disabled: this.busy, action: () => { this.commit(false) } })
        }
      }.width('100%')
    }.width('100%').height('100%').padding({ left: 20, right: 20, top: 15, bottom: 20 })
  }

  @Builder
  private planRow(record: MedicationConfigRecord) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 8 }) {
        Column({ space: 3 }) {
          Text(record.name).fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).maxLines(2)
          Text(this.scheduleDetails(record)).fontSize(13).fontColor(HEALTH_MUTED)
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([HEALTH_DISABLED])
          .accessibilityLevel('no')
      }.width('100%')
    }.width('100%').constraintSize({ minHeight: 56 }).backgroundColor(Color.Transparent)
      .padding({ left: 14, right: 14, top: 8, bottom: 8 })
      .onClick(() => { this.openEditor(record.name) })
  }

  @Builder
  private timeGroup(group: MedicationTimeGroup) {
    Column() {
      Text(group.time).fontSize(20).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT)
        .width('100%').padding({ left: 14, right: 14, top: 10, bottom: 8 })
      ForEach(group.records, (record: MedicationConfigRecord) => {
        Divider().color(HEALTH_BORDER).opacity(0.55).margin({ left: 14, right: 14 })
        this.planRow(record)
      }, (record: MedicationConfigRecord) => JSON.stringify(record))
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
        HealthButton({ label: '新增药品', text: true, disabled: this.emptyRecord === null,
          action: () => { this.openEditor() } })
      }.width('100%')
      if (this.loadError.length > 0) {
        Text(this.loadError).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      if (this.records.length === 0) {
        if (this.loadError.length === 0) {
          Text(this.emptyRecord === null ? '正在读取服药计划' : '暂无服药计划')
            .fontSize(14).fontColor(HEALTH_MUTED).width('100%').padding(14)
            .constraintSize({ minHeight: 50 }).backgroundColor(Color.White).borderRadius(10)
        }
      } else {
        ForEach(this.timeGroups(), (group: MedicationTimeGroup) => {
          this.timeGroup(group)
        }, (group: MedicationTimeGroup) => JSON.stringify(group))
      }
    }.width('100%').bindSheet($$this.sheet, this.editor(), {
      height: SheetSize.LARGE, backgroundColor: Color.White, showClose: false,
      onDisappear: (): void => { this.sheet = false }
    })
  }
}
