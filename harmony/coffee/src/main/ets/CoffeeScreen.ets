export interface CoffeeListItem {
  id: string
  title: string
  subtitle: string
  overview: string
  amounts: string
}

export interface CoffeeCard {
  id: string
  title: string
  pourCount: number
  ratio: string
  water: string
  cup: string
  dose: string
  grinder: string
  rpm: string
  notes: string
  pours: string[]
}

const PAPER: string = '#F6F1E8'
const INK: string = '#2C241D'
const MUTED: string = '#66584B'
const ACCENT: string = '#873F2C'
const DARK: string = '#111111'
const LIGHT: string = '#F7F3EE'
const BLUE: string = '#AEBEDB'
const TILE_COLOURS: string[] = ['#EADAB6', '#EBCFC4', '#DDE6D2', '#E5DCEF']
const TILE_INKS: string[] = ['#745C2D', '#894A3C', '#495F40', '#665375']

@Component
export struct CoffeeScreen {
  @Prop recipes: CoffeeListItem[] = []
  @Prop homeRecipes: CoffeeListItem[] = []
  @Prop selected: CoffeeCard | undefined = undefined
  @Prop query: string = ''
  @Prop hasRecent: boolean = false
  @Prop showingAll: boolean = false
  @Prop syncing: boolean = false
  @Prop canSync: boolean = false
  @Prop notice: string = ''
  onSync: () => void = () => {}
  onSelect: (id: string) => void = () => {}
  onSearch: (query: string) => void = () => {}
  onAll: () => void = () => {}
  onBack: () => void = () => {}

  @Builder
  private recipeRow(recipe: CoffeeListItem, index: number) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 12 }) {
        Stack() {
          SymbolGlyph($r('sys.symbol.leaf')).fontSize(20).fontColor([TILE_INKS[index % TILE_INKS.length]])
        }.width(46).height(46).borderRadius(12).backgroundColor(TILE_COLOURS[index % TILE_COLOURS.length])
          .accessibilityLevel('no-hide-descendants')
        Column({ space: 5 }) {
          Text(recipe.title).fontSize(17).fontWeight(FontWeight.Bold).fontColor(INK)
            .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
          Text(recipe.subtitle).fontSize(13).fontColor(MUTED).width('100%')
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Stack() {
          SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(18).fontColor([ACCENT])
        }.width(36).height(36).borderRadius(18).backgroundColor('#F5EBE0')
          .accessibilityLevel('no-hide-descendants')
      }.width('100%').padding({ top: 12, bottom: 12, left: 12, right: 16 })
    }.width('100%').constraintSize({ minHeight: 74 }).padding(0).borderRadius(14)
      .backgroundColor('#FFFCF5').onClick(() => { this.onSelect(recipe.id) })
  }

  @Builder
  private featured(recipe: CoffeeListItem) {
    Stack({ alignContent: Alignment.End }) {
      Image($r('app.media.coffee_beans')).width('33%').height('100%')
        .objectFit(ImageFit.Cover).accessibilityLevel('no')
      Row() {
        Column() {
          if (this.hasRecent) {
            Text('最近冲煮').fontSize(12).fontColor(ACCENT).fontWeight(FontWeight.Bold)
              .margin({ bottom: 12 }).width('100%')
          }
          Text(recipe.title).fontSize(23).fontWeight(FontWeight.Bold).fontColor(INK)
            .maxLines(3).textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
          Text(recipe.overview).fontSize(13).fontColor(MUTED).width('100%').margin({ top: 9 })
          if (recipe.amounts) {
            Text(recipe.amounts).fontSize(18).fontColor(INK).width('100%').margin({ top: 6 })
          }
          Blank()
          Button({ type: ButtonType.Normal }) {
            Row({ space: 10 }) {
              Text('查看配方').fontSize(13).fontColor(Color.White).fontWeight(FontWeight.Bold)
              SymbolGlyph($r('sys.symbol.arrow_right')).fontSize(16).fontColor([Color.White])
            }
          }.height(44).padding({ left: 14, right: 14 })
            .borderRadius(22).backgroundColor(ACCENT).onClick(() => { this.onSelect(recipe.id) })
        }.width('67%').height('100%').padding(16).alignItems(HorizontalAlign.Start)
      }.width('100%').height('100%')
    }.width('100%').height(218).backgroundColor('#F1DED0').borderRadius(18).clip(true)
  }

  @Builder
  private home() {
    Scroll() {
      Column({ space: 10 }) {
        Row() {
          Text(this.hasRecent ? '常用配方' : '配方').fontSize(29).fontColor(INK)
            .fontWeight(FontWeight.Bold).layoutWeight(1)
          Button({ type: ButtonType.Normal }) {
            Row({ space: 8 }) {
              Text('全部配方').fontSize(13).fontColor(ACCENT).fontWeight(FontWeight.Bold)
              SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(14).fontColor([ACCENT])
            }
          }.height(44).padding({ left: 8, right: 0 }).backgroundColor(Color.Transparent)
            .onClick(() => { this.onAll() })
        }.width('100%').margin({ bottom: 8 })
        if (this.homeRecipes.length) {
          this.featured(this.homeRecipes[0])
          ForEach(this.homeRecipes.slice(1), (recipe: CoffeeListItem, index: number) => {
            this.recipeRow(recipe, index)
          }, (recipe: CoffeeListItem) => JSON.stringify(recipe))
        }
      }.width('100%').padding({ left: 22, right: 22, bottom: 16 })
    }.width('100%').layoutWeight(1).align(Alignment.TopStart)
  }

  @Builder
  private listing() {
    TextInput({ text: this.query, placeholder: '搜索配方' }).height(44)
      .fontColor(INK).backgroundColor('#FFFCF5').margin({ left: 16, right: 16, bottom: 10 })
      .onChange((value: string) => { this.onSearch(value) })
    List({ space: 10 }) {
      ForEach(this.recipes, (recipe: CoffeeListItem, index: number) => {
        ListItem() { this.recipeRow(recipe, index) }
      }, (recipe: CoffeeListItem) => JSON.stringify(recipe))
    }.width('100%').layoutWeight(1).padding({ left: 16, right: 16, bottom: 16 })
  }

  @Builder
  private metric(value: string, label: string, dark: boolean) {
    Column({ space: 4 }) {
      Text(value).fontSize(18).fontWeight(FontWeight.Bold).fontColor(dark ? LIGHT : '#1E2A40')
      Text(label).fontSize(12).fontColor(dark ? '#B9B2AB' : '#1E2A40')
    }.layoutWeight(1)
  }

  @Builder
  private detail(recipe: CoffeeCard) {
    Scroll() {
      Column({ space: 14 }) {
        Column({ space: 12 }) {
          Text(recipe.pourCount ? recipe.pourCount + ' 段注水' : '暂无注水参数')
            .fontSize(13).fontColor('#1E2A40').width('100%')
          Text(recipe.title).fontSize(26).fontWeight(FontWeight.Bold).fontColor('#1E2A40').width('100%')
          Row() {
            this.metric(recipe.ratio, '粉水比', false)
            this.metric(recipe.water, '计划水量', false)
            this.metric(recipe.cup, '杯型', false)
          }.width('100%')
        }.width('100%').padding(16).borderRadius(15).backgroundColor(BLUE)
        Row() {
          this.metric(recipe.dose, '粉量', true)
          this.metric(recipe.grinder, '研磨档位', true)
          this.metric(recipe.rpm, '转速', true)
        }.width('100%').padding(14).backgroundColor('#242424').borderRadius(12)
        if (recipe.notes) Text(recipe.notes).fontSize(14).fontColor('#B9B2AB').width('100%')
        if (recipe.pours.length) {
          Text('注水').fontSize(18).fontWeight(FontWeight.Bold).fontColor(LIGHT).width('100%')
          ForEach(recipe.pours, (pour: string) => {
            Text(pour).fontSize(14).fontColor(LIGHT).width('100%').padding({ top: 6, bottom: 6 })
            Divider().color('#353230')
          })
        }
      }.width('100%').padding(16)
    }.width('100%').layoutWeight(1).align(Alignment.TopStart)
  }

  build() {
    Column() {
      Row({ space: 8 }) {
        if (this.selected || this.showingAll) {
          Button('返回', { type: ButtonType.Normal }).height(44).backgroundColor(Color.Transparent)
            .fontColor(this.selected ? LIGHT : ACCENT).onClick(() => { this.onBack() })
        }
        Text(this.selected ? '配方详情' : this.showingAll ? '全部配方' : '咖啡')
          .fontSize(18).fontWeight(FontWeight.Bold)
          .layoutWeight(1).fontColor(this.selected ? LIGHT : INK)
        if (!this.selected) {
          Button(this.syncing ? '下载中' : '同步配方', { type: ButtonType.Normal }).height(44)
            .fontSize(13).fontColor(ACCENT).borderRadius(22).backgroundColor('#F1DED0')
            .enabled(this.canSync && !this.syncing)
            .onClick(() => { this.onSync() })
        }
      }.width('100%').constraintSize({ minHeight: 44 }).padding({ left: 22, right: 22 })
      if (this.selected) {
        this.detail(this.selected)
      } else {
        if (!this.showingAll) Divider().color('#DDD0BF').margin({ left: 22, right: 22 })
        if (this.notice || (this.showingAll ? !this.recipes.length : !this.homeRecipes.length)) {
          Text(this.notice || (this.syncing ? '正在下载配方' : this.showingAll && this.query.trim() ?
            '没有匹配的配方' : '暂无配方')).fontSize(14).fontColor(MUTED)
            .width('100%').padding({ left: 22, right: 22, top: 8, bottom: 8 })
        }
        if (this.showingAll) {
          this.listing()
        } else {
          this.home()
        }
      }
    }.width('100%').height('100%').backgroundColor(this.selected ? DARK : PAPER)
      .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
  }
}
