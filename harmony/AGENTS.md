## 职责

`harmony/` 按应用划分子目录。

- `assistant/` 是 Loki Assistant 手机助手的 DevEco Studio 工程根目录，包含应用配置、`entry/` 模块、构建脚本和签名材料。应用通过 Stage 模式 ArkTS 提供手机端入口，通过 iroh 与电脑完成扫码绑定和状态查询。业务 HTTP 服务在电脑本机提供。
- `health/`、`coffee/`、`archive/`、`password/`、`agent-viewer/`、`dy/`、`reader/`、`rss/` 分别维护个人健康、咖啡管理、归档、密码管理、AI 远程对话、Dy、本地阅读和 RSS 阅读。rss 消费电脑 services 的 elfeed 接口，业务逻辑在 `library/service-proxy` 的 rss 模块，HAR 两屏（未读列表与阅读页）只做展示，不提供订阅选择与标签功能。各应用的入口页位于各自 HAR 的 `src/main/ets/pages/`，由 entry 声明的 `UIAbility` 通过命名路由加载，并接入共用的 Workspace。各 HAR 随手机助手的 entry HAP 构建。
- Health 使用 Daily 健康测量行作为持久化和备份模型。Health Kit、蓝牙和日记同步均合并到同一张测量表。与日记的同步状态记录在测量行上，设备的采集和连接状态存放于本机设备相关表。修改状态和双向同步规则见 `docs/health.org` 的「手机端健康测量与双向同步设计」。
- `password/` 持电脑 pass 库的密文镜像与 HUKS 指纹门禁包裹的私钥材料，并提供本机 GPG 文件解密。条目明文经解密返回值进入界面，文件明文经匿名共享内存交给调用方。同步、密钥和文件解密流程见 `docs/password.org`。
- `app-ui/` 维护手机助手与业务应用共用的标题栏、弹出菜单和设备连接状态样式。
- `org-renderer/` 是 Org 与 Markdown 的复用渲染组件。调用方注入 `library/org-parser/` 的原生解析入口，两种格式共用排版样式。

## 手机助手约定

以下路径与应用内的 `make` 命令均以 `assistant/` 为根目录。

### ArkTS 代码布局

以下目录均位于 `entry/src/main/ets/`。

- `pages/` 放置手机助手的当前设备、设备管理和设置页面，由 `main_pages.json` 注册。
- `panels/` 放置能注册到「当前设备」的插件及其专用代码，按设备信息、邮件、Slack、应用启动器和 Agent Shell 分别维护在 `device/`、`mail/`、`slack/`、`launcher/` 和 `agent-shell/`。
- `components/` 放置页面共用组件和当前设备页的面板容器。面板长按进入编辑、排序、左滑删除及恢复由 `CurrentDeviceWidgets.ets` 统一负责。
- `app/` 只放置跨应用公用的应用状态、导航、布局存储、面板接口和注册入口；只服务于单个业务应用的代码维护在 `harmony/` 下该应用自己的目录中，如 Dy 的下载后台任务在 `dy/src/main/ets/`，不在 `app/` 下按应用分子目录。 `entryability/` 放置 UIAbility 入口及主窗口加载代码， `workspace/` 放置 Rust Workspace 的 ArkTS 适配。

以上仅覆盖 `src/main`。构建变体专属的代码与资源位于 `entry/src/private/` 和 `entry/src/public/`，与 `src/main` 同级，由 target 的 `sourceRoots` 与 `resource.directories` 选择其一参与构建，见「构建变体」。

### 依赖倒置

- 展示组件只消费渲染所需的数据和操作回调。应用层负责当前设备的选择、设备身份与数据的对应关系及订阅，并在数据变化后发布事件，驱动界面更新。
- 各面板独立订阅自身展示所需的数据，只在这些数据或影响自身显示与交互的状态发生变化时刷新。应用层按面板提供所需的数据，比较其实际内容后发布更新。
- 当前设备页面的面板容器只依赖 `app/CurrentDevicePanel.ets` 定义的接口和注册表。面板通过接口提供稳定 ID、标题、渲染入口和 `supportsEditing`。面板容器按布局配置排序、隐藏及恢复，并把内部编辑状态传给声明支持编辑的面板。依赖电脑数据的面板断链时以灰色显示最近一次快照，重连后刷新。首页面板只显示已有数据，连接状态详情在设备管理中查看。应用启动器独立打开各应用窗口。
- 具体面板和默认注册顺序由 `app/BuiltInPanels.ets` 负责组装。新增面板实现约定并在组装入口注册，容器通过同一接口渲染。
- 应用启动器消费 `panels/launcher/AppLaunchers.ets` 定义的入口接口及注册表。应用清单通过组装入口注入，各项提供稳定 ID、名称、图标和启动目标。启动器负责入口排序、删除、恢复与桌面快捷方式，并独立保存布局。

### 实现约定

- `entry/src/main/ets/entryability/EntryAbility.ets` 是应用入口 Ability。
- `entry/src/main/ets/pages/Index.ets` 提供当前设备页的导航和生命周期。`components/CurrentDeviceWidgets.ets` 通过面板注册表排列控件，负责面板拖动和 Preferences 保存。`app/CurrentDeviceLayout.ets` 处理旧版布局迁移、顺序和隐藏状态，`app/CurrentDeviceState.ets` 管理当前设备状态监听。`pages/Devices.ets` 负责用 Scan Kit 扫码添加电脑、选择唯一 Network 目标和处理绑定失败记录。`pages/Settings.ets` 负责手机名称编辑。三个页面共用 `app_ui` 提供的 `AppPage` 标题栏。首页右上角「更多」提供设备管理和设置，子页标题栏提供返回。`ets/app/Application.ets` 管理电脑列表、手机名称、目标选择、绑定结果与完整配置持久化。
- `ets/app/NavigatorManager.ets` 统一管理首屏、应用内导航和完整的逻辑页面路径。EntryAbility 在加载主窗口前解析 Want，首屏只加载路径的末级页面，逐级返回时再加载尚未显示的父页面。Want 和 Debug 导航测试接口使用 `Index`、`Devices`、`Settings` 页面名称，由 NavigatorManager 转换为 ArkUI 页面路径。测试服务通过 `httpApiEnabled` 临时启停，仅监听设备回环地址。调试监听另注册 `PUT /api/v1/test/binding`（`ets/app/TestBinding.ets`）：body 为配对 payload JSON 字符串，转调 `Application.addService` 走与扫码相同的校验与绑定流程，供模拟器等无扫码路径设备完成绑定；随监听同门控（DEBUG 变体 + 启动参数 + loopback）。
- `app_ui` 的 `PopupMenu` 提供可复用的弹出菜单。调用方传入触发内容和带稳定 ID 的菜单项，可为每项指定系统图标。组件按文字与图标测量宽度并统一外观。
- 应用内入口与桌面快捷方式都使用显式 Want 启动各自的 Ability。业务页面由对应 HAR 提供。EntryAbility 管理手机助手导航，手机助手与 AI 远程对话通过 `app/SharedApplication.ets` 共用进程级 Workspace。
- Rust `Workspace` 创建 Tokio runtime 与唯一 `Arc<Network>`，不从应用数据中自动选择目标。调试 HTTP 监听与连接由同一个 Workspace 持有，ArkTS 初始化时通过 `registerHttpRoute` 注册导航的路径、方法和处理函数，`GET /service/…` 复用当前 Network 与绑定凭据。`storage.rs` 只解释本机随机身份，其余 JSON 由应用层解释，沿用私有 `devices.json`、`0600` 权限与原子替换；损坏禁止覆盖，私钥不向 ArkTS 导出。
- `Network` 只设置一个 `Service`，提供 `set_service()`、`service()`、异步 `request()` 和 `request_sse()`，不提供公开 `bind()` 或确认方法。未绑定配置中的 `auto_binding` 交给 Network 自动异步执行，成功保存凭据、失败保存错误，结果通过 `service()` 获取。业务保存返回的完整 `endpoint_id/relay_url/relay_token/binding`，下次读取后重新设置恢复连接。不得按请求重建 Workspace、查找全局 Network 或维护多个 Network 目标。
- `BindingState` 使用 `Unbound` / `Binding` / `Failed { error }` / `Bound { credential }` 数据 Union，凭据由电脑绑定接口签发并用于每次业务请求，不能以业务布尔值或绑定时间代替。只有绑定接口允许不携带凭据；状态查询也必须验证身份和 token。
- `ResponsError` 是直接返回的数据 Union，分为未设置、未绑定、网络、取消、Services 和参数错误，各分支分别定义 reason。ArkTS 请求采用成功/错误回调，直接返回 Union，不包装成 Error 类。
- `library/service-proxy` 提供网络绑定、请求与响应类型、缓存以及泛型监听。邮件和 Slack 各自定义服务端交互与业务类型。应用内 `workspace.rs` 负责实例和生命周期，`rust/src/napi.rs` 用 Rust 宏导出 NAPI 绑定。完整配置供业务存储，凭据不进入 UI、错误、监控或日志，Rust Debug 隐藏凭据。
- 面向 UI 的接口由 Rust 定义，展示所需的数据字段由 Rust 模块随记录一并给出，ArkTS 不维护业务映射表。NAPI 只向 UI 暴露 Rust 已声明的类型和方法，由 `entry/src/main/rust/` 内的 Rust 宏生成绑定及 ArkTS 类型声明。每个导出的类型和方法与 Rust 声明一一对应，保留所属类型、参数、返回值、错误及回调语义。
- NAPI 仅负责机械的跨语言值转换、Rust 对象句柄与回调转发，不加入业务。禁止在绑定中新增业务字段、合并或拆分 Rust 方法、以字符串操作名代替显式方法，或加入业务校验、状态管理和流程编排。业务规则、状态结构和生命周期由对应的 Rust 模块定义；平台资源（图标、显示文案等）的引用映射留在 ArkTS，按 Rust 给出的类型键在资源配置中登记。
- `Workspace.stop()` 先同步通知网络关闭，再等待未完成请求取消回调并释放 runtime；NAPI 取消和停止信号不等待异步工作线程。停止须幂等，停止后不隐式重新打开。
- 手机绑定时上报在设置页编辑的本机显示名称和 `device_type: mobile`。服务代理订阅 `GET /status` 的 SSE 流，同步电脑名称、设备类型、Slack 和邮件状态。邮件业务通过代理发起 `POST /mail/sync`，优先从邮件 SSE 接收进度，必要时由共享状态订阅跟踪任务。名称和类型仅用于展示。
- 界面显示绑定阶段和服务代理提供的连接状态。HarmonyOS 只向 Workspace 上报默认网络可用性，Rust 代理区分本机无网络、中转不可用和电脑不在线。界面订阅代理的连接过程和状态快照，退到后台时解除。有本地观察者时，代理为当前选中电脑维持一条状态流，自动重连并以首帧同步最新状态。新观察者加入进行中的连接。绑定失败来自 Service 的 ResponsError，提示删除后重新扫码绑定。删除当前记录清除 Network，保存失败保留原记录。不存在待确认状态或旧邀请重试恢复；自动绑定结束后清除一次性 `auto_binding`，失败结果持久化后不自动重试。

- `scripts/build-device-network.sh` 使用 Rust `aarch64-unknown-linux-ohos` 与 DevEco NDK 构建 ARM64 `liblokiworkspace.so`。`make test` 测试真实应用层代码与 Rust 网络模块；services 的真实 relay 测试调用手机接口，验证凭据和 HTTP 分发。
- `bundleName` 使用在华为开发者后台登记的应用包名 `cc.github.wangjian1009.assistant`，由 `AppScope/app.json5` 定义。
- 应用和 Ability 引用 `$media:app_layered_icon`，由系统裁切桌面图标的底板。启动窗口引用静态 `$media:app_icon`。资源 PNG 由根目录 `make export-resources` 从 `resources/svg/` 公共母版统一导出，不手工编辑。
- 使用 DevEco Studio 内置 Hvigor 构建；常用操作统一维护在本目录 `Makefile` 和根目录 `Makefile` 中。
- 构建产物、Hvigor 缓存和依赖目录不提交到仓库。
- `signing/` 管理调试证书、Profile、密码保护的 PKCS#12 密钥库和签名配置。密钥库密码从 macOS Keychain 读取。签名工具的编译产物放在 Git 忽略的 `.signing/`。
- `make build` 先检查 SDK 并安装 OHPM 依赖，显式指定 Debug 模式与可调试标记，通过 Hvigor 的 `PackingCheck` 和 `CollectDebugSymbol` 打包，再由 `scripts/sign-hap.cjs` 独立签名；安装入口只使用已签名 HAP。
- `install`、`run`、`deploy` 统一通过 `scripts/select-hdc-target.sh` 选择设备；默认选择唯一已连接真机。`install` 和 `run` 可显式指定模拟器，`deploy` 始终要求真机并顺序完成构建、安装、启动。

### 构建变体

手机助手有两个构建变体，`bundleName` 相同，区别只在于是否包含 Dy。

- `private` 包含 Dy，是 `PRODUCT` 的默认值，日常开发、`make deploy` 与自用安装都走这个变体。
- `public` 不包含 Dy，只用于提交应用商店。

变体由 `assistant/build-profile.json5` 的 `app.products` 定义，`make PRODUCT=public build` 选择，`deploy` 固定 `private`，`PRODUCT` 取其他值时 Makefile 直接报错，避免静默产出另一个变体。

hvigor 在工程加载阶段无条件校验 `app.products` 中存在名为 `default` 的 product（`hvigor-ohos-plugin` 的 `validateContainsDefault`），`-p product=` 绕不过去。因此 `private` 只是 Makefile 层的语义名，工程配置里对应 `default`。两个变体各绑定一个同名 target（`default` 与 `public`），由 `HVIGOR_VARIANT` 一并映射；hvigor 任务名前缀、`-p module=entry@<target>`、`-p product=`、产物路径与 `scripts/sign-hap.cjs` 的入参都用映射后的名字，产物是 `entry/build/<变体>/outputs/<变体>/entry-<变体>-signed.hap`。`build-profile.json5` 由 `scripts/sign-hap.cjs` 以 `JSON.parse` 读取，虽是 json5 后缀但不能写注释，变体说明维护在本节与 `assistant/README.org`。

某个应用只在部分变体中提供时，要在另一个变体中彻底摘除，不能只隐藏界面入口。hvigor 的 product/target 机制只提供三种差异化手段：`targets[].source.sourceRoots`（源码根，追加且无法排除 `src/main`）、`targets[].resource.directories`（资源目录，整体替换默认值）与 `arkOptions.buildProfileFields`（编译期标量常量）。它没有条件编译（`arkOptions` 的 schema 是闭合枚举，无 `define`），没有排除单个源文件的配置（`compileEntry` 是 `GenerateLoaderJson` 的 private 字段），也不能按 product 覆盖 `module.json5`——`getSourceSetByTargetName` 对自定义 target 一律回落到 `src/main`，`targets[].source.abilities` 只被 FA 模型的 legacy 任务消费。缺口由 `entry/hvigorfile.ts` 的插件用官方 `OhosModuleContext` API 补齐。以 Dy 为例需同时覆盖四层：

- ArkTS 依赖与 Ability 声明：`applyToProducts` 对 HAR 模块无效（`checkHasTargetApplyProduct` 对 HAR 直接返回 true），`module.json5` 也不能按 product 覆盖，只能在 `entry/hvigorfile.ts` 的自定义插件里按 `target.getCurrentProduct().getProductName()` 判断，用 `setModuleJsonOpt()` 摘掉 `DyAbility` 声明、`setDependenciesOpt()` 摘掉 `dy` 依赖。声明摘除后 `DyAbility.ets` 不再进入编译入口图。判据取「非 `default` 即剔除」，新增变体默认不含 Dy；插件须校验最终结果并在剔除失败时中断构建。
- Rust 符号：`assistant_private` cargo feature 由 `library/service-proxy` 定义、`entry/src/main/rust` 转发，`dy` 模块与 `Workspace.dy()` 都挂在该 feature 下。`scripts/build-device-network.sh` 只在 `private` 传 `--features assistant_private`，public 的 `.so` 中不残留 Dy 符号。
- 专属权限：`buildOption.removePermissions` 只摘 HAR/HSP 依赖带入的权限，本模块 `module.json5` 里声明的会被 `getRemovePermissionSet` 显式跳过并告警，因此只服务于 Dy 的 `ohos.permission.KEEP_BACKGROUND_RUNNING` 也在同一个插件里从 `moduleJsonOpt` 删除。
- 界面入口与专属资源：`entry/build-profile.json5` 给两个 target 分别配 `source.sourceRoots` 指向 `./src/private` 与 `./src/public`，两目录下各有一份同名 `VariantSettingsEntry.ets`，private 是 Dy 入口、public 是空实现。共用的 `pages/Settings.ets` 以 `import { VariantSettingsEntry } from 'entry/VariantSettingsEntry'` 引用：裸包名的首段必须等于 importer 所属模块的包名（`entry/oh-package.json5` 的 `name`），其余分段才拼到 sourceRoot 下解析（`addSourceRootsIntoImportSpecifiers` 的 `r===c` 判据），写成 `'VariantSettingsEntry'` 会被当成外部依赖而解析失败。DyAbility 的 `label` 引用的 `dy_title` 放在 `src/private/resources/base/element/string.json`；private target 的 `resource.directories` 必须同时列出 `./src/main/resources`（该字段整体替换默认值而非追加），restool 按资源名逐条合并，不会整文件覆盖，public target 不配该字段即走默认的 `src/main/resources`。跨变体共用的代码不得 import 只在单一变体中存在的模块，也不得引用只在该变体定义的资源。

`#[napi]` 宏按 `impl` 块整体展开，块内单个方法上的 `#[cfg]` 会留下悬空的 `*_c_callback` 注册并编译失败，变体专属的 NAPI 入口必须独立成一个带 `#[cfg]` 的 `impl` 块。

`entry/src/main/cpp/types/liblokiworkspace/index.d.ts` 由 `scripts/generate-napi-types.cjs` 从 cargo 的类型元数据生成并提交到仓库，同目录的 `models.d.ts` 是拼接用的输入而非产物。生成脚本按 class 名合并多个 `#[napi] impl` 块的方法，变体专属方法单独成块时不会互相覆盖。该文件由 `private` 变体维护，`public` 构建不重新生成，避免抹掉 Dy 类型。
