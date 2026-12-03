import { OrgRenderer } from 'org_renderer'
import { ViewerPermission, ViewerPermissionOption } from './ConversationLayout'

const PANEL: string = '#1B1F28'
const SELECTED: string = '#282F42'
const BORDER: string = '#303744'
const TEXT: string = '#F1F3FA'
const ACCENT: string = '#C2CCFF'
const ACCENT_TEXT: string = '#182143'
const RED: string = '#FFB4B1'
const AMBER: string = '#F5CF92'
const DETAIL: string = '#929DB1'

function toolKindLabel(kind: string): string {
  switch (kind) {
    case 'execute': return '执行命令'
    case 'read': return '读取文件'
    case 'edit': return '修改文件'
    case 'delete': return '删除文件'
    case 'move': return '移动文件'
    case 'search': return '检索内容'
    case 'fetch': return '网络请求'
    case 'think': return '思考'
    default: return ''
  }
}

@Component
export struct PermissionPrompt {
  @Prop permission: ViewerPermission
  @Prop fallbackText: string = ''
  @Prop busyOption: string = ''
  @Prop submitted: boolean = false
  @Prop error: string = ''
  parseDocument: (source: string, format: string) => string = () => ''
  onOpenWebLink: (url: string) => void = () => {}
  onRespond: (permissionId: string, optionId: string) => void = () => {}

  private primary(option: ViewerPermissionOption): boolean {
    return option.kind === 'allow_once'
  }

  private danger(option: ViewerPermissionOption): boolean {
    return option.kind.startsWith('reject')
  }

  build() {
    Column({ space: 10 }) {
      Row({ space: 6 }) {
        SymbolGlyph($r('sys.symbol.exclamationmark_circle')).fontSize(13).fontColor([AMBER])
        Text('等待授权').fontSize(12).fontWeight(FontWeight.Medium).fontColor(AMBER)
        if (toolKindLabel(this.permission.toolKind)) {
          Text(toolKindLabel(this.permission.toolKind)).fontSize(12).fontColor(DETAIL)
        }
      }.width('100%')
      if (this.permission.title) {
        OrgRenderer({ source: this.permission.title, format: 'auto', subdued: true,
          zoomEnabled: false, parse: this.parseDocument, onOpenWebLink: this.onOpenWebLink })
      } else if (this.fallbackText) {
        Text(this.fallbackText).width('100%').fontSize(14).fontColor(TEXT)
          .lineHeight(22).wordBreak(WordBreak.BREAK_ALL)
      }
      Flex({ wrap: FlexWrap.Wrap }) {
        ForEach(this.permission.options, (option: ViewerPermissionOption) => {
          Button(this.busyOption === option.optionId ? '提交中' : option.label,
            { type: ButtonType.Normal })
            .height(36).fontSize(13).borderRadius(8)
            .padding({ left: 14, right: 14 })
            .margin({ right: 8, top: 4 })
            .fontColor(this.primary(option) ? ACCENT_TEXT : this.danger(option) ? RED : TEXT)
            .backgroundColor(this.primary(option) ? ACCENT : this.danger(option) ? Color.Transparent : SELECTED)
            .border({ width: this.primary(option) ? 0 : 1, color: BORDER })
            .enabled(this.busyOption === '' && !this.submitted)
            .onClick(() => { this.onRespond(this.permission.id, option.optionId) })
        }, (option: ViewerPermissionOption) => option.optionId)
      }.width('100%')
      if (this.error) {
        Text(this.error).width('100%').fontSize(12).fontColor(RED)
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
      .padding(12).borderRadius(12)
      .backgroundColor(PANEL).border({ width: 1, color: BORDER })
  }
}
