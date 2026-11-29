import { ACCENT, ERROR_TEXT, PANEL_RADIUS, SELECTED_SURFACE, TOUCH_SIZE } from './AppPage'

export const SWIPE_ACTION_WIDTH: number = TOUCH_SIZE
export const SWIPE_ACTION_GAP: number = 4
const SWIPE_ACTION_SURFACE: number = 32

export interface SwipeMenuAction {
  id: string
  label: string
  icon: Resource
  destructive?: boolean
  enabled?: boolean
  description?: string
  action: () => void
}

export interface SwipeMenuReorder {
  start: () => void
  move: (offset: number) => void
  finish: (offset: number) => void
  cancel: () => void
}

@Component
export struct SwipeMenuActions {
  @Prop actions: SwipeMenuAction[] = []
  @Prop buttonWidth: number = SWIPE_ACTION_WIDTH

  build() {
    Row({ space: SWIPE_ACTION_GAP }) {
      ForEach(this.actions, (item: SwipeMenuAction) => {
        Button({ type: ButtonType.Normal }) {
          Stack() {
            SymbolGlyph(item.icon).fontSize(18).fontColor([item.destructive ? ERROR_TEXT : ACCENT])
              .accessibilityLevel('no')
          }.width(Math.min(this.buttonWidth, SWIPE_ACTION_SURFACE)).height(SWIPE_ACTION_SURFACE)
            .backgroundColor(item.destructive ? '#49252D' : SELECTED_SURFACE).borderRadius(8)
        }.width(this.buttonWidth).height(TOUCH_SIZE).padding(0)
          .backgroundColor(Color.Transparent).enabled(item.enabled !== false)
          .accessibilityText(item.label)
          .accessibilityDescription(item.description ?? '')
          .onClick(() => { item.action() })
      }, (item: SwipeMenuAction) => item.id + ':' + (item.enabled !== false))
    }.padding({ left: SWIPE_ACTION_GAP }).alignItems(VerticalAlign.Center)
  }
}

@Component
export struct SwipeMenu {
  @Prop itemId: string = ''
  @Prop actions: SwipeMenuAction[] = []
  @Prop buttonWidth: number = SWIPE_ACTION_WIDTH
  @Link openedItem: string
  @BuilderParam content: () => void
  reorder?: SwipeMenuReorder

  private isOpen(): boolean {
    return this.actions.length > 0 && this.openedItem === this.itemId
  }

  private finishSwipe(offset: number): void {
    if (this.actions.length === 0) return
    if (offset < -18) {
      this.openedItem = this.itemId
    } else if (offset > 18 && this.isOpen()) {
      this.openedItem = ''
    }
  }

  @Builder
  private surface() {
    Stack({ alignContent: Alignment.End }) {
      if (this.isOpen()) {
        SwipeMenuActions({ actions: this.actions, buttonWidth: this.buttonWidth })
      }
      Column() {
        this.content()
      }.width('100%').translate({
        x: this.isOpen() ? -this.actions.length * (this.buttonWidth + SWIPE_ACTION_GAP) : 0
      })
        .accessibilityDescription(this.actions.length > 0 ? '左滑显示操作' : '')
    }.width('100%').clip(true).borderRadius(PANEL_RADIUS)
  }

  build() {
    Stack() {
      if (this.reorder) {
        Stack() {
          this.surface()
        }.width('100%').priorityGesture(
          GestureGroup(GestureMode.Exclusive,
            GestureGroup(GestureMode.Sequence,
              LongPressGesture({ duration: 330 }),
              PanGesture({ direction: PanDirection.Horizontal, distance: 8 })
                .onActionStart(() => {
                  this.openedItem = ''
                  this.reorder?.start()
                })
                .onActionUpdate((event: GestureEvent) => { this.reorder?.move(event.offsetX) })
                .onActionEnd((event: GestureEvent) => { this.reorder?.finish(event.offsetX) })
                .onActionCancel(() => { this.reorder?.cancel() })),
            PanGesture({ direction: PanDirection.Horizontal, distance: 8 })
              .onActionEnd((event: GestureEvent) => { this.finishSwipe(event.offsetX) })))
      } else if (this.actions.length > 0) {
        Stack() {
          this.surface()
        }.width('100%').gesture(PanGesture({ direction: PanDirection.Horizontal, distance: 8 })
          .onActionEnd((event: GestureEvent) => { this.finishSwipe(event.offsetX) }))
      } else {
        this.surface()
      }
    }.width('100%')
  }
}
