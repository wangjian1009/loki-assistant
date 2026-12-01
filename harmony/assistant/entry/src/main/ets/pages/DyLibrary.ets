import { DyLibraryScreen } from 'dy'

@Entry
@Component
struct DyLibrary {
  @State private playing: string = ''

  onBackPress(): boolean {
    if (this.playing) this.playing = ''
    else this.getUIContext().getRouter().back()
    return true
  }

  build() {
    Stack() {
      DyLibraryScreen({ playing: this.$playing })
    }.width('100%').height('100%')
  }
}
