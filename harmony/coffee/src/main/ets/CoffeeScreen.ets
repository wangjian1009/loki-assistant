export interface CoffeeCard {
  id: string
  title: string
  subtitle: string
  summary: string
  metrics: string[]
  pours: string[]
  studio: boolean
  grind: boolean
}

export interface CoffeeHistory {
  id: string
  title: string
  date: string
  method: string
  note: string
}

const PAPER: string = '#F6F1E8'
const INK: string = '#2C241D'
const MUTED: string = '#66584B'
const ACCENT: string = '#873F2C'
const DETAIL: string = '#111111'
const LIGHT: string = '#F7F3EE'
const BLUE: string = '#AEBEDB'

@Component
export struct CoffeeScreen {
  @Prop title: ResourceStr
  @Prop page: string = 'home'
  @Prop recent: CoffeeCard[] = []
  @Prop recipes: CoffeeCard[] = []
  @Prop history: CoffeeHistory[] = []
  @Prop selected: CoffeeCard | undefined = undefined
  @Prop syncing: boolean = false
  @Prop canSync: boolean = false
  @Prop pending: number = 0
  @Prop notice: string = ''
  @Prop brewState: string = ''
  @Prop recording: boolean = false
  onSync: () => void = () => {}
  onNavigate: (page: string) => void = () => {}
  onSelect: (id: string) => void = () => {}
  onBrew: () => void = () => {}
  onCancelBrew: () => void = () => {}
  onRecord: (title: string, note: string, recipe: string) => void = () => {}
  @State private manualTitle: string = ''
  @State private manualNote: string = ''
  @State private manualRecipe: string = ''
  @State private query: string = ''

  @Builder
  private coffeeToolbar() {
    Row({ space: 8 }) {
      if (this.page !== 'home') {
        Button('返回', { type: ButtonType.Normal }).height(44).backgroundColor(Color.Transparent)
          .fontColor(this.page === 'detail' ? LIGHT : ACCENT)
          .onClick(() => { this.onNavigate('back') })
      }
      Text(this.page === 'detail' ? '配方详情' : this.page === 'journal' ? '咖啡日志' :
        this.page === 'manual' ? '记一杯手冲' : this.page === 'all' ? '全部配方' : this.title)
        .fontSize(18).fontWeight(FontWeight.Bold).layoutWeight(1).fontColor(this.page === 'detail' ? LIGHT : INK)
      if (this.page === 'home') {
        Button('日志', { type: ButtonType.Normal }).height(44).fontColor(ACCENT)
          .backgroundColor(Color.Transparent).onClick(() => { this.onNavigate('journal') })
        Button(this.syncing ? '同步中' : '同步', { type: ButtonType.Normal }).height(44).fontColor(ACCENT)
          .backgroundColor('#F1DED0').enabled(this.canSync && !this.syncing).onClick(() => { this.onSync() })
      }
    }.width('100%').height(60).padding({ left: 16, right: 16 })
  }

  @Builder
  private recipeRow(recipe: CoffeeCard, featured: boolean) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 12 }) {
        Column({ space: 7 }) {
          if (featured) Text('最近冲煮').fontSize(12).fontColor(ACCENT).fontWeight(FontWeight.Bold)
          Text(recipe.title).fontSize(featured ? 23 : 16).fontWeight(FontWeight.Bold).fontColor(INK)
            .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
          Text(recipe.subtitle).fontSize(13).fontColor(MUTED).width('100%')
          if (featured) Text(recipe.summary).fontSize(16).fontColor(INK).width('100%')
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(18).fontColor([ACCENT])
      }.width('100%').padding(16)
    }.width('100%').constraintSize({ minHeight: featured ? 148 : 72 })
      .borderRadius(14).backgroundColor(featured ? '#F1DED0' : '#FFFCF5')
      .padding(0).onClick(() => { this.onSelect(recipe.id) })
  }

  @Builder
  private recipeList() {
    Scroll() {
      Column({ space: 10 }) {
        if (this.page === 'home') {
          Row() {
            Text('常用配方').fontSize(28).fontWeight(FontWeight.Bold).fontColor(INK).layoutWeight(1)
            Button('全部配方', { type: ButtonType.Normal }).height(44).fontColor(ACCENT)
              .backgroundColor(Color.Transparent).onClick(() => { this.query = ''; this.onNavigate('all') })
          }.width('100%')
          if (this.recipes.length === 0) {
            Text('同步电脑上的配方后即可离线查看').fontSize(14).fontColor(MUTED).width('100%').padding({ top: 12 })
          } else if (this.recent.length === 0) {
            Text('冲煮后，用过的配方会显示在这里').fontSize(14).fontColor(MUTED).width('100%')
            ForEach(this.recipes.slice(0, 4), (recipe: CoffeeCard) => {
              this.recipeRow(recipe, false)
            }, (recipe: CoffeeCard) => recipe.id)
          } else {
            ForEach(this.recent.slice(0, 5), (recipe: CoffeeCard, index: number) => {
              this.recipeRow(recipe, index === 0)
            }, (recipe: CoffeeCard) => recipe.id)
          }
        } else {
          TextInput({ text: this.query, placeholder: '搜索配方' }).height(44)
            .fontColor(INK).backgroundColor('#FFFCF5').onChange((value: string) => { this.query = value })
          ForEach(this.recipes.filter(recipe => recipe.title.toLowerCase().includes(this.query.trim().toLowerCase())),
            (recipe: CoffeeCard) => { this.recipeRow(recipe, false) }, (recipe: CoffeeCard) => recipe.id)
        }
      }.width('100%').padding({ left: 16, right: 16, top: 10, bottom: 20 })
    }.width('100%').layoutWeight(1).align(Alignment.TopStart)
  }

  @Builder
  private detail(recipe: CoffeeCard) {
    Scroll() {
      Column({ space: 14 }) {
        Column({ space: 12 }) {
          Text(recipe.subtitle).fontSize(13).fontColor('#1E2A40').width('100%')
          Text(recipe.title).fontSize(26).fontWeight(FontWeight.Bold).fontColor('#1E2A40').width('100%')
          Text(recipe.summary).fontSize(19).fontWeight(FontWeight.Medium).fontColor('#1E2A40').width('100%')
        }.width('100%').padding(16).borderRadius(15).backgroundColor(BLUE)
        Row({ space: 12 }) {
          ForEach(recipe.metrics, (metric: string) => {
            Text(metric).fontSize(13).fontColor(LIGHT).layoutWeight(1).textAlign(TextAlign.Center)
          })
        }.width('100%').padding(14).backgroundColor('#242424').borderRadius(12)
        Text('注水').fontSize(18).fontWeight(FontWeight.Bold).fontColor(LIGHT).width('100%')
        ForEach(recipe.pours, (pour: string) => {
          Text(pour).fontSize(14).fontColor(LIGHT).width('100%').padding({ top: 8, bottom: 8 })
          Divider().color('#353230')
        })
      }.width('100%').padding(16)
    }.width('100%').layoutWeight(1)
    Column({ space: 5 }) {
      if (this.brewState === 'ready') {
        Text(recipe.grind ? '备好咖啡豆、滤杯和接杯，在机身启动' : '备好咖啡粉、滤杯和接杯，在机身启动')
          .fontSize(13).fontColor(LIGHT)
        Button('取消', { type: ButtonType.Normal }).height(44).width('100%').backgroundColor(BLUE)
          .fontColor('#1E2A40').onClick(() => { this.onCancelBrew() })
      } else {
        Button(this.brewState === 'cancelling' ? '正在取消' : this.brewState ? '正在连接并发送配方' : '开始冲煮', { type: ButtonType.Normal }).height(50).width('100%')
          .backgroundColor(BLUE).fontColor('#1E2A40').enabled(recipe.studio && !this.brewState)
          .onClick(() => { this.onBrew() })
        Text(recipe.studio ? '发送配方后，在机身确认' : '当前冲煮仅支持 xBloom Studio')
          .fontSize(12).fontColor('#B9B2AB')
      }
    }.width('100%').padding({ left: 16, right: 16, top: 8, bottom: 12 })
  }

  @Builder
  private journal() {
    Column({ space: 12 }) {
      Button('记一杯手冲', { type: ButtonType.Normal }).height(44).width('100%')
        .backgroundColor(ACCENT).fontColor(Color.White).onClick(() => {
          this.manualTitle = ''; this.manualNote = ''; this.manualRecipe = ''; this.onNavigate('manual')
        })
      if (!this.history.length) Text('还没有咖啡日志').fontSize(14).fontColor(MUTED).width('100%')
      List({ space: 8 }) {
        ForEach(this.history, (entry: CoffeeHistory) => {
          ListItem() {
            Column({ space: 6 }) {
              Text(entry.title).fontSize(16).fontWeight(FontWeight.Bold).fontColor(INK)
              Text(entry.date + ' · ' + entry.method).fontSize(13).fontColor(MUTED)
              if (entry.note) Text(entry.note).fontSize(14).fontColor(INK)
            }.width('100%').alignItems(HorizontalAlign.Start).backgroundColor('#FFFCF5').borderRadius(12).padding(14)
          }
        }, (entry: CoffeeHistory) => entry.id)
      }.width('100%').layoutWeight(1)
    }.width('100%').layoutWeight(1).padding(16)
  }

  @Builder
  private manual() {
    Scroll() {
      Column({ space: 12 }) {
        TextInput({ text: this.manualTitle, placeholder: '咖啡名称' }).height(48).fontColor(INK)
          .backgroundColor('#FFFCF5').onChange((value: string) => { this.manualTitle = value })
        TextArea({ text: this.manualNote, placeholder: '备注（可选）' }).height(100).fontColor(INK)
          .backgroundColor('#FFFCF5').onChange((value: string) => { this.manualNote = value })
        if (this.recipes.length > 0) {
          Text('关联配方（可选）').fontSize(14).fontColor(MUTED).width('100%')
          TextInput({ text: this.query, placeholder: '搜索配方' }).height(44)
            .fontColor(INK).backgroundColor('#FFFCF5').onChange((value: string) => { this.query = value })
          ForEach(this.recipes.filter(recipe => recipe.title.toLowerCase().includes(this.query.trim().toLowerCase())).slice(0, 8),
            (recipe: CoffeeCard) => {
              Button(recipe.title, { type: ButtonType.Normal }).width('100%').height(44)
                .backgroundColor(this.manualRecipe === recipe.id ? '#F1DED0' : '#FFFCF5').fontColor(INK)
                .onClick(() => {
                  this.manualRecipe = this.manualRecipe === recipe.id ? '' : recipe.id
                  if (this.manualRecipe) this.manualTitle = recipe.title
                })
            }, (recipe: CoffeeCard) => recipe.id)
        }
      }.width('100%').padding(16)
    }.width('100%').layoutWeight(1)
    Button('保存日志', { type: ButtonType.Normal }).width('90%').height(48).backgroundColor(ACCENT).fontColor(Color.White)
      .margin({ bottom: 12 }).enabled(!this.recording && !!this.manualTitle.trim())
      .onClick(() => { this.onRecord(this.manualTitle, this.manualNote, this.manualRecipe) })
  }

  build() {
    Column() {
      this.coffeeToolbar()
      if (this.notice || this.pending) {
        Text(this.notice || (this.pending + ' 项待同步')).fontSize(13)
          .fontColor(this.page === 'detail' ? LIGHT : ACCENT).width('100%').padding({ left: 16, right: 16, bottom: 8 })
      }
      if (this.page === 'detail' && this.selected) {
        this.detail(this.selected)
      } else if (this.page === 'journal') {
        this.journal()
      } else if (this.page === 'manual') {
        this.manual()
      } else {
        this.recipeList()
      }
    }.width('100%').height('100%').backgroundColor(this.page === 'detail' ? DETAIL : PAPER)
  }
}
