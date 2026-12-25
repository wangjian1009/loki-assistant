import { ViewerForm, ViewerFormField, ViewerFormOption } from './ConversationLayout'
import { formResponse, initialFormValues, toggleFormOption, ViewerFormAction, ViewerFormValues } from './FormValues'

const PANEL: string = '#1B1F28'
const SELECTED: string = '#282F42'
const BORDER: string = '#303744'
const TEXT: string = '#F1F3FA'
const ACCENT: string = '#C2CCFF'
const ACCENT_TEXT: string = '#182143'
const RED: string = '#FFB4B1'
const DETAIL: string = '#929DB1'

@Component
export struct FormPrompt {
  @Prop @Watch('resetValues') form: ViewerForm
  @Prop busy: boolean = false
  @Prop submitted: boolean = false
  @Prop @Watch('responseChanged') error: string = ''
  onRespond: (formId: string, action: ViewerFormAction, values: ViewerFormValues) => void = () => {}
  @State private values: Map<string, string[]> = new Map<string, string[]>()

  @State private inputError: string = ''
  private initialForm: string = ''

  aboutToAppear(): void {
    this.resetValues()
  }

  private resetValues(): void {
    // 提交状态或错误变化会让 ArkUI 重新复制 @Prop，只有表单内容变化时才重设输入。
    const snapshot = JSON.stringify(this.form)
    if (this.initialForm === snapshot) return
    this.initialForm = snapshot
    this.values = initialFormValues(this.form)
    this.inputError = this.error
  }

  private responseChanged(): void {
    this.inputError = this.error
  }

  private selected(field: ViewerFormField, option: ViewerFormOption): boolean {
    return (this.values.get(field.key) ?? []).includes(option.value)
  }

  private setInput(field: ViewerFormField, value: string[]): void {
    const values = new Map(this.values)
    values.set(field.key, value)
    this.values = values
    this.inputError = ''
  }

  private submit(): void {
    const response = formResponse(this.form, this.values)
    this.inputError = response.error
    if (!response.error) this.onRespond(this.form.id, 'accept', response.values)
  }

  @Builder
  private fieldView(field: ViewerFormField) {
    Column({ space: 6 }) {
      Text(field.title + (field.required ? ' *' : '') + (field.type === 'multi-select' ? '（可多选）' : ''))
        .width('100%').fontSize(14).fontWeight(FontWeight.Medium).fontColor(TEXT)
      if (field.description) {
        Text(field.description).width('100%').fontSize(13).fontColor(DETAIL)
      }
      if (field.type === 'single-select' || field.type === 'multi-select') {
        ForEach(field.options, (option: ViewerFormOption) => {
          Column({ space: 4 }) {
            Text((this.selected(field, option) ? '✓ ' : '') + option.title)
              .width('100%').fontSize(14).fontColor(this.selected(field, option) ? ACCENT_TEXT : TEXT)
            if (option.description) {
              Text(option.description).width('100%').fontSize(13)
                .fontColor(this.selected(field, option) ? ACCENT_TEXT : DETAIL)
            }
          }.width('100%').padding(10).borderRadius(8)
            .backgroundColor(this.selected(field, option) ? ACCENT : SELECTED)
            .border({ width: 1, color: this.selected(field, option) ? ACCENT : BORDER })
            .enabled(!this.busy && !this.submitted)
            .onClick(() => {
              this.setInput(field, toggleFormOption(field, this.values.get(field.key) ?? [], option.value))
            })
        }, (option: ViewerFormOption) => field.key + ':' + option.value)
      } else if (field.type === 'boolean') {
        Toggle({ type: ToggleType.Switch, isOn: this.values.get(field.key)?.[0] === 'true' })
          .selectedColor(ACCENT).enabled(!this.busy && !this.submitted)
          .onChange((value: boolean) => { this.setInput(field, [String(value)]) })
      } else if (field.type === 'string' || field.type === 'number' || field.type === 'integer') {
        TextArea({ text: this.values.get(field.key)?.[0] ?? '',
          placeholder: field.type === 'string' ? '输入内容' : field.type === 'integer' ? '输入整数' : '输入数字' })
          .width('100%').fontSize(14).fontColor(TEXT).backgroundColor(SELECTED)
          .enabled(!this.busy && !this.submitted)
          .onChange((value: string) => { this.setInput(field, [value]) })
      } else {
        Text('此字段暂不支持手机编辑').fontSize(12).fontColor(DETAIL)
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  build() {
    Column({ space: 10 }) {
      Row({ space: 6 }) {
        SymbolGlyph($r('sys.symbol.questionmark_circle')).fontSize(13).fontColor([ACCENT])
        Text('等待填写').fontSize(12).fontWeight(FontWeight.Medium).fontColor(ACCENT)
      }.width('100%')
      if (this.form.message) {
        Text(this.form.message).width('100%').fontSize(14).fontColor(TEXT)
      }
      ForEach(this.form.fields, (field: ViewerFormField) => {
        this.fieldView(field)
      }, (field: ViewerFormField) => JSON.stringify(field))
      Row({ space: 8 }) {
        Button(this.busy ? '提交中' : '提交', { type: ButtonType.Normal }).height(36).borderRadius(8)
          .fontColor(ACCENT_TEXT).backgroundColor(ACCENT).enabled(!this.busy && !this.submitted)
          .onClick(() => { this.submit() })
        Button('拒绝', { type: ButtonType.Normal }).height(36).borderRadius(8)
          .fontColor(RED).backgroundColor(Color.Transparent).border({ width: 1, color: BORDER })
          .enabled(!this.busy && !this.submitted)
          .onClick(() => { this.onRespond(this.form.id, 'decline', {}) })
        Button('取消', { type: ButtonType.Normal }).height(36).borderRadius(8)
          .fontColor(TEXT).backgroundColor(SELECTED).enabled(!this.busy && !this.submitted)
          .onClick(() => { this.onRespond(this.form.id, 'cancel', {}) })
      }.width('100%')
      if (this.inputError) {
        Text(this.inputError).width('100%').fontSize(12).fontColor(RED)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(12).borderRadius(12)
      .backgroundColor(PANEL).border({ width: 1, color: BORDER })
  }
}
