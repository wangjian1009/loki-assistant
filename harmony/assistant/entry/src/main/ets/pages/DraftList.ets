import { common } from '@kit.AbilityKit'
import { PAGE_BACKGROUND, SURFACE, BORDER, PRIMARY_TEXT, SECONDARY_TEXT, ACCENT,
  TITLE_SIZE, BODY_SIZE, META_SIZE, TOUCH_SIZE, PAGE_INSET,
  PANEL_RADIUS } from '../components/AppPage'
import { Application } from '../app/Application'
import { DraftRecord, DraftStore } from '../app/DraftStore'

@Entry
@Component
struct DraftList {
  @StorageLink('lokiApplication') application: Application | undefined = undefined
  @State private drafts: DraftRecord[] = []
  @State private loading: boolean = true
  private draftStore?: DraftStore

  async aboutToAppear(): Promise<void> {
    const directory = AppStorage.get<string>('lokiDraftDirectory')
    if (directory) {
      this.draftStore = new DraftStore(directory)
      await this.loadDrafts()
    }
  }

  async onPageShow(): Promise<void> {
    await this.loadDrafts()
  }

  private async loadDrafts(): Promise<void> {
    if (!this.draftStore) return
    this.loading = true
    try {
      this.drafts = await this.draftStore.load()
    } catch (_) {
      this.drafts = []
    }
    this.loading = false
  }

  private async deleteDraft(id: string): Promise<void> {
    await this.draftStore?.remove(id)
    this.drafts = this.drafts.filter((d: DraftRecord) => d.id !== id)
  }

  private openDraft(draft: DraftRecord): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      context.startAbility({
        bundleName: context.abilityInfo.bundleName,
        moduleName: 'entry',
        abilityName: 'DraftComposerAbility',
        parameters: {
          lokiDraftComposerParams: JSON.stringify({
            mode: 'session',
            sessionId: draft.sessionId,
            sessionTitle: draft.sessionTitle,
            editId: draft.id
          })
        }
      })
    } catch (_) {
      console.error('打开草稿失败')
    }
  }

  private closePage(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.terminateSelf()
  }

  private formatTime(ts: number): string {
    const now = Date.now()
    const diff = now - ts
    if (diff < 60 * 1000) return '刚刚'
    if (diff < 60 * 60 * 1000) return Math.floor(diff / (60 * 1000)) + ' 分钟前'
    if (diff < 24 * 60 * 60 * 1000) return Math.floor(diff / (60 * 60 * 1000)) + ' 小时前'
    const d = new Date(ts)
    return `${d.getMonth() + 1}/${d.getDate()}`
  }

  build() {
    Column() {
      Row() {
        Text('草稿箱')
          .fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          .layoutWeight(1)
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.xmark')).fontSize(18).fontColor([ACCENT])
        }
        .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).borderRadius(PANEL_RADIUS)
        .backgroundColor(Color.Transparent)
        .onClick(() => { this.closePage() })
      }
      .width('100%').padding({ left: PAGE_INSET, right: 4, top: 4, bottom: 4 })
      .constraintSize({ minHeight: 52 })

      Divider().color(BORDER).strokeWidth(0.5)

      if (this.loading) {
        Column() {
          LoadingProgress().color(ACCENT).width(24).height(24)
        }
        .width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      } else if (this.drafts.length === 0) {
        Column() {
          SymbolGlyph($r('sys.symbol.doc')).fontSize(32).fontColor([BORDER])
          Text('暂无草稿').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).margin({ top: 8 })
        }
        .width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      } else {
        List({ space: 2 }) {
          ForEach(this.drafts, (draft: DraftRecord) => {
            ListItem() {
              Row() {
                Column() {
                  Text(draft.text || '无内容')
                    .fontSize(BODY_SIZE).fontColor(draft.text ? PRIMARY_TEXT : SECONDARY_TEXT)
                    .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
                    .lineHeight(20)
                  Row({ space: 8 }) {
                    if (draft.attachments.length > 0) {
                      Text('📎 ' + draft.attachments.length + ' 个附件')
                        .fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    } else {
                      Text('无附件').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    }
                    Text('·').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    Text(this.formatTime(draft.updatedAt)).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    if (draft.sessionTitle) {
                      Text('·').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                      Text(draft.sessionTitle).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    } else {
                      Text('·').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                      Text('未指定会话').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                    }
                  }
                }
                .layoutWeight(1).alignItems(HorizontalAlign.Start)

                Button({ type: ButtonType.Normal }) {
                  SymbolGlyph($r('sys.symbol.trash')).fontSize(16).fontColor([SECONDARY_TEXT])
                }
                .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).backgroundColor(Color.Transparent)
                .onClick(() => { this.deleteDraft(draft.id) })
              }
              .width('100%').padding({ left: PAGE_INSET, right: 8, top: 14, bottom: 14 })
              .borderRadius(PANEL_RADIUS)
              .onClick(() => { this.openDraft(draft) })
            }
          })
        }
        .layoutWeight(1).scrollBar(BarState.Off)
      }
    }
    .width('100%').height('100%').backgroundColor(PAGE_BACKGROUND)
    .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
  }
}
