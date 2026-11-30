import { ACCENT, BODY_SIZE, CONTENT_GAP, PRIMARY_TEXT, SURFACE, TOUCH_SIZE } from '../../components/AppPage'
import { SwipeMenu, SwipeMenuAction } from '../../components/SwipeMenu'

export type MailRowAction = 'read' | 'archive' | 'trash'

@Component
export struct MailRow {
  @Prop messageId: string
  @Prop subject: string
  @Prop actionPending: boolean = false
  @Link openedMenu: string
  onOpen: () => void = () => {}
  onAction: (action: MailRowAction) => void = () => {}

  private actions(): SwipeMenuAction[] {
    return [
      { id: 'read', label: '标记为已读', icon: $r('sys.symbol.checkmark'),
        enabled: !this.actionPending, action: () => { this.onAction('read') } },
      { id: 'archive', label: '归档', icon: $r('sys.symbol.folder'),
        enabled: !this.actionPending, action: () => { this.onAction('archive') } },
      { id: 'trash', label: '删除', icon: $r('sys.symbol.trash'), destructive: true,
        enabled: !this.actionPending, action: () => { this.onAction('trash') } }
    ]
  }

  @Builder
  private title() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: CONTENT_GAP }) {
        Text(this.subject).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).layoutWeight(1)
          .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(14).fontColor([ACCENT]).accessibilityLevel('no')
      }.width('100%')
    }.width('100%').constraintSize({ minHeight: TOUCH_SIZE }).padding(0).backgroundColor(SURFACE)
      .accessibilityText(this.subject).onClick(() => {
        if (this.openedMenu === this.messageId) {
          this.openedMenu = ''
          return
        }
        this.onOpen()
      })
  }

  build() {
    SwipeMenu({ itemId: this.messageId, openedItem: $openedMenu, actions: this.actions(),
      content: () => { this.title() } })
  }
}
