import { DeviceRecord, MedicationPlan } from 'liblokiworkspace.so'
import { HealthButton } from '../HealthButton'
import { HEALTH_ACCENT, HEALTH_DANGER, HEALTH_MUTED, HEALTH_SHADE, HEALTH_TEXT } from '../HealthTrend'
import { dose } from './MedicationOverview'

@Component
export struct PillBoxCompartments {
  @Prop device: DeviceRecord
  @Prop plans: MedicationPlan[] = []
  onSave: (plan: MedicationPlan) => Promise<void> = async () => {}
  onClear: (device: string, compartment: number) => Promise<void> = async () => {}
  @State private editing: boolean = false
  @State private compartment: number = 1
  @State private nameText: string = ''
  @State private quantityText: string = ''
  @State private unitText: string = ''
  @State private timeText: string = ''
  @State private saving: boolean = false
  @State private editingExisting: boolean = false
  @State private error: string = ''

  private plan(compartment: number): MedicationPlan | undefined {
    return this.plans.find(plan => plan.device === this.device.stableId && plan.compartment === compartment)
  }

  private open(compartment: number): void {
    const saved = this.plan(compartment)
    this.compartment = compartment
    this.nameText = saved?.name ?? ''
    this.quantityText = saved?.quantity.toString() ?? ''
    this.unitText = saved?.unit ?? '片'
    this.timeText = saved?.time ?? ''
    this.editingExisting = saved !== undefined
    this.error = ''
    this.editing = true
  }

  private async save(clear: boolean): Promise<void> {
    if (this.saving) { return }
    this.saving = true
    this.error = ''
    try {
      if (clear) {
        await this.onClear(this.device.stableId, this.compartment)
      } else {
        await this.onSave({
          device: this.device.stableId, compartment: this.compartment, name: this.nameText,
          quantity: Number(this.quantityText), unit: this.unitText, time: this.timeText
        })
      }
      this.editing = false
    } catch (error) {
      this.error = (error as Error).message || '无法保存药仓'
    } finally {
      this.saving = false
    }
  }

  @Builder
  private tile(compartment: number, plan: MedicationPlan | undefined) {
    Button({ type: ButtonType.Normal }) {
      Column({ space: 3 }) {
        Text(compartment.toString() + ' 号仓').fontSize(12).fontColor(HEALTH_MUTED).width('100%')
        Row({ space: 4 }) {
          if (plan !== undefined) {
            Text(plan.name).fontSize(14).fontColor(HEALTH_TEXT).layoutWeight(1)
              .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
            Text(dose(plan)).fontSize(11).fontColor(HEALTH_MUTED).maxLines(1)
            SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(11).fontColor([HEALTH_MUTED])
              .accessibilityLevel('no')
          } else {
            Text('空仓').fontSize(14).fontColor(HEALTH_MUTED).layoutWeight(1)
            SymbolGlyph($r('sys.symbol.plus')).fontSize(16).fontColor([HEALTH_ACCENT])
              .accessibilityLevel('no')
          }
        }.width('100%')
      }.width('100%')
    }.layoutWeight(1).constraintSize({ minHeight: 50 }).padding({ left: 9, right: 9, top: 5, bottom: 5 })
      .backgroundColor(HEALTH_SHADE).borderRadius(8)
      .accessibilityText(compartment.toString() + ' 号仓，' +
        (plan === undefined ? '空仓' : plan.name + ' ' + dose(plan)))
      .onClick(() => { this.open(compartment) })
  }

  @Builder
  private field(label: string, value: string, placeholder: string, limit: number, type: InputType,
    onChange: (value: string) => void) {
    Column({ space: 4 }) {
      Text(label).fontSize(12).fontColor(HEALTH_MUTED).width('100%')
      TextInput({ text: value, placeholder }).fontSize(15).height(44).borderRadius(9)
        .backgroundColor(HEALTH_SHADE).type(type).maxLength(limit).enabled(!this.saving)
        .accessibilityText(label).onChange(onChange)
    }.width('100%')
  }

  @Builder
  private editor() {
    Scroll() {
      Column({ space: 12 }) {
        Text((this.editingExisting ? '编辑 ' : '添加药品 · ') + this.compartment.toString() + ' 号仓')
          .fontSize(22).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).width('100%')
        this.field('药品', this.nameText, '药品名称', 80, InputType.Normal,
          (value: string) => { this.nameText = value })
        Row({ space: 12 }) {
          Column() {
            this.field('每次数量', this.quantityText, '数量', 12, InputType.NUMBER_DECIMAL,
              (value: string) => { this.quantityText = value })
          }.layoutWeight(1)
          Column() {
            this.field('单位', this.unitText, '如 片、粒', 12, InputType.Normal,
              (value: string) => { this.unitText = value })
          }.layoutWeight(1)
        }.width('100%')
        this.field('服药时间', this.timeText, 'HH:mm', 5, InputType.Normal,
          (value: string) => { this.timeText = value })
        if (this.error.length > 0) {
          Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
        }
        Row({ space: 8 }) {
          HealthButton({ label: '取消', text: true, disabled: this.saving, action: () => { this.editing = false } })
          Blank()
          if (this.editingExisting) {
            HealthButton({ label: '清空', text: true, disabled: this.saving, action: () => { this.save(true) } })
          }
          HealthButton({ label: '保存', primary: true, disabled: this.saving, action: () => { this.save(false) } })
        }.width('100%')
      }.width('100%').padding({ left: 20, right: 20, top: 15, bottom: 20 })
    }.width('100%').height('100%').align(Alignment.Top)
  }

  build() {
    Column({ space: 6 }) {
      Row({ space: 6 }) {
        this.tile(1, this.plan(1))
        this.tile(2, this.plan(2))
      }.width('100%')
      Row({ space: 6 }) {
        this.tile(3, this.plan(3))
        this.tile(4, this.plan(4))
      }.width('100%')
    }.width('100%').bindSheet($$this.editing, this.editor(), {
      height: SheetSize.MEDIUM, backgroundColor: Color.White, showClose: false,
      onDisappear: (): void => { this.editing = false }
    })
  }
}
