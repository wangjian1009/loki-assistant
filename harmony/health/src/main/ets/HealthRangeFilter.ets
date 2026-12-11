import { PeriodKind, localDate, periodRange, rangeLabel, todayString } from './HealthDateRange'
import { HEALTH_ACCENT, HEALTH_MUTED, HEALTH_SHADE, HEALTH_TEXT } from './HealthTrend'
import { DETAIL, DETAIL_CONTROL_REGION } from './details/HealthDetailStyle'

interface RangeOption {
  kind: PeriodKind
  label: string
}

const RANGE_OPTIONS: RangeOption[] = [
  { kind: PeriodKind.Day, label: '日' },
  { kind: PeriodKind.Week, label: '周' },
  { kind: PeriodKind.Month, label: '月' },
  { kind: PeriodKind.HalfYear, label: '半年' },
  { kind: PeriodKind.Year, label: '年' }
]

@Component
export struct HealthRangeFilter {
  @Prop kind: PeriodKind = PeriodKind.Week
  @Prop date: string = todayString()
  @BuilderParam content?: () => void
  onChange: (kind: PeriodKind, date: string) => void = () => {}

  private chooseDate(): void {
    this.getUIContext().showDatePickerDialog({
      start: new Date(1900, 0, 1),
      end: new Date(),
      selected: new Date(this.date + 'T00:00:00'),
      onDateAccept: (selected: Date) => { this.onChange(this.kind, localDate(selected)) }
    })
  }

  @Builder
  private periodSelector() {
    Stack() {
      Row().width('100%').height(DETAIL.controlHeight)
        .borderRadius(DETAIL.controlHeight / 2).backgroundColor(HEALTH_SHADE)
        .hitTestBehavior(HitTestMode.None).accessibilityLevel('no')
      Row() {
        ForEach(RANGE_OPTIONS, (option: RangeOption) => {
          Button({ type: ButtonType.Normal }) {
            Text(option.label).fontSize(DETAIL.body)
              .fontWeight(this.kind === option.kind ? FontWeight.Bold : FontWeight.Medium)
              .fontColor(this.kind === option.kind ? HEALTH_ACCENT : HEALTH_TEXT)
              .width('100%').height(DETAIL.controlHeight - 6).textAlign(TextAlign.Center)
              .backgroundColor(this.kind === option.kind ? Color.White : Color.Transparent)
              .borderRadius(DETAIL.controlHeight / 2)
          }.height(DETAIL.touchHeight).layoutWeight(1).padding(0).backgroundColor(Color.Transparent)
            .accessibilitySelected(this.kind === option.kind)
            .onClick(() => { this.onChange(option.kind, this.date) })
        }, (option: RangeOption) => option.label)
      }.width('100%').padding({ left: 3, right: 3 })
    }.width('100%')
  }

  @Builder
  private dateSelector() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 4 }) {
        Text(rangeLabel(this.kind, periodRange(this.kind, this.date))).fontSize(DETAIL.body)
          .fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
        SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(12).fontColor([HEALTH_MUTED])
          .accessibilityLevel('no')
      }
    }.height(DETAIL.controlHeight).padding(0).backgroundColor(Color.Transparent)
      .responseRegion(DETAIL_CONTROL_REGION).accessibilityDescription('选择日期')
      .onClick(() => { this.chooseDate() })
  }

  build() {
    Column({ space: DETAIL.sectionGap }) {
      this.periodSelector()
      Column({ space: DETAIL.controlGap }) {
        this.dateSelector()
        if (this.content) {
          this.content()
        }
      }.width('100%').alignItems(HorizontalAlign.Start).padding(DETAIL.cardInset)
        .borderRadius(DETAIL.cardRadius).backgroundColor(Color.White)
    }.width('100%')
  }
}
