## 职责

`services/` 承载控制中心的 Rust 服务层，提供本机 HTTP 能力并编排 Emacs、语音和 macOS 平台服务。它继承仓库根目录的约定；实现说明和使用方式写在 `README.org`，跨模块协议写在 `docs/`。

## 范围

当前实现控制中心服务框架、配置中心、控制中心登录启动、系统通知模块、只读密码查询、Emacs gateway 与浏览器全文捕获。菜单栏状态界面属于 `apps/center/`，根目录 `emacs/` 提供 HTTP 客户端、通知发送、全文捕获和 Customize 风格的服务配置管理界面。不得在此目录复制 SwiftUI 界面或提前建立旧版会话引擎。

`modules/network/` 维护 `relay_url`、`relay_token` 配置、本地身份、中转注册和告警。配置成功落盘后，提交回调通过 channel 通知中转任务读取最新设置。中转任务管理候选注册、连接监控和远程请求分发。注册等待期间仍可查询和使用当前活动连接，其他配置可以继续提交。注册失败保留当前连接与邀请，并通过共享 `AlertService` 发布告警 `network.relay-registration`。注册恢复或关闭中转时清理对应告警。入口发出初始化请求，失败不影响本机 HTTP。没有固定对端或备用 relay。网络模块通过 `StatusService` 的请求队列发布 `network/my`，状态 HTTP 接口属于 `modules/status`。

扫码绑定同样归属 `modules/network/`：`routes.rs` 提供五个邀请与设备管理接口，`pairing.rs` 管理单次邀请和绑定事务，`peers.rs` 通过配置模块读写设备绑定。绑定是远程通道上的 `POST /network/bindings`，复用当前 relay Endpoint 与唯一 ALPN，由通道层特判免 `binding_token` 但要求中转会话活跃。对端身份只取自 iroh 已认证连接，请求体不接受未知字段；持久化成功后才消费邀请，接受的磁盘事务不因请求取消而中断。配置成功切换取消旧邀请，失败与撤销保留邀请。令牌不进入日志、通知、状态与发现元数据，HTTP 响应禁止缓存；测试使用临时文件、临时身份和本机随机端口 relay。

手机通过远程通道的 `GET /network/session` 查询电脑身份、在线状态与绑定时间，不再有独立的 `device-status/1` 协议。连接纳入既有跟踪和解绑撤销；未绑定或已解绑返回 `peer-not-bound`。除绑定接口外，所有远程请求必须携带绑定后签发的凭据。真实 relay 测试调用手机 Rust 客户端，并以真实 HTTP/1.1 over QUIC 手写通道验证绑定、配置恢复、状态和解绑。

`remote.rs` 实现唯一 ALPN `loki-assistant/services/1` 上的 HTTP/1.1 over QUIC 隧道和 `HttpDispatcher`：每个请求独占一条双向 stream，stream 上跑一次真实 HTTP/1.1 交换（`Connection: close` + hyper 单连接服务 + `TokioIo`），将 method/path/query/headers/body 转为进程内 HTTP request 调用现有 Router；业务模块不另写远程分发。通道层限制请求体 4 MiB（超限 413 `request-too-large`）、hyper 头部缓冲 64 KiB、响应头发送超时 30 秒；并发额度为全局 64 JSON/16 SSE、每设备 8/8，超限 429，每条连接的 stream 处理任务不超过 16 个。旧版自定义 JSON 信封请求由 hyper 直接返回 400。Services 组合根通过 `attach_remote(&runtime)` 注入 Weak runtime 的 Router 工厂，共用现有业务和 RuntimeState，不重复构造服务或引入循环持有。每条 stream 重新验证认证身份、绑定、随机 `binding_token` 和 API 访问范围；`#[loki_api(access = "paired")]` 显式开放，默认 local，discover 同时暴露 access。HttpDispatcher 按实际选中的路由和方法校验访问范围，并将认证后的 Endpoint ID 注入 Axum 请求扩展及 `x-loki-device` 与 `x-loki-remote-devices` 请求头。业务权限检查使用请求扩展，loopback HTTP 入口移除这两个请求头。邀请与绑定管理、Emacs 和通知接口仅供本机调用；密码接口中只读明文查询仅供本机，密文同步与私钥导出（`access = "paired"`）对已绑定设备开放。手机通过 `GET /status` 读取状态，通过 `POST /mail/sync-runs` 触发邮件同步，通过 `PUT /slack/conversations/{id}/unread/read-position` 标记 Slack 未读摘要为已读。其余 Slack 业务接口仅供本机调用。

绑定成功生成并持久化每个手机的随机 256 bit `binding_token`，仅在认证绑定响应中交付；有效邀请入队，超时定时丢弃，成功绑定后立即移出有效队列；后续重复、过期或未知邀请一律返回 `pairing-expired`，不再次签发 token。仅保留最近 128 条供本机查询的结果元数据，不保存令牌摘要或原 token。重新扫码绑定替换凭据，解绑删除。`peers.rs` 的 StoredPeer 独立于公开 Peer DTO，设备列表、邀请查询、监控、Debug 和日志不泄露 token。远程请求经 `Authorization: Bearer` 头验证 token，通道剥离该头后才注入认证身份，凭据不透传给业务 handler。旧授权无 token 时必须重新扫码，不开放无凭据恢复接口。

二维码由 `qr_code.rs` 在阻塞工作线程中生成 PNG，经创建响应的 `qr_code_png_base64` 返回；仅保留令牌摘要，不缓存图片或原始令牌。图片编码失败须保留原邀请。设备管理界面属于 Emacs，托盘不提供绑定入口；服务端测试实际解码生成图片并比较完整 payload。

`modules/service/` 在服务组合时向共享 `StatusService` 发布进程 `start_at`（Unix 秒）、只读 `name` 和 `device_type: computer`。Mac 优先使用系统设置中的电脑名称。手机从 `GET /status` 读取这些设备状态，绑定时上报 `device_name` 与 `device_type: mobile`。名称和类型仅用于展示。

服务只面向本机 loopback。新增 HTTP 能力须使用版本化 JSON API，并在 `docs/control-center-services.org` 更新边界；不要让 HTTP 路由直接依赖 `emacsclient` 的命令行细节。

有序范围查询使用业务资源边界续查。约定见 `docs/core-module-interface.org` 的「HTTP 查询响应原则」。

`modules/doc/` 在相同路径模板上提供 `GET /doc/{id}` 与 `POST /doc/{target}`。services 通过 Emacs gateway 转交文档 ID 或捕获目标与 Org 全文，返回标准 HTTP 结果。Emacs 文档模块决定模板、归档位置、查重与索引。稍后阅读由 `/doc/read-later/entries` 和对应条目路由处理。

`modules/password/` 提供本机只读查询与绑定设备密文同步协议。服务在加载用户配置前定位 `gpg`，并从进程环境的 `PASSWORD_STORE_DIR` 或 `$HOME/.password-store` 确定密码库。业务 HTTP 提供 `GET /password/entries` 和 `GET /password/entries/{*file}`；面向已绑定设备另提供 `GET /password/sync/files`、`GET`/`HEAD /password/sync/files/{*file}`、`PUT /password/sync/files/{*file}` 和 `GET /password/key`。文件系统负责条目枚举、路径边界检查和密文的原子更新，GnuPG 命令经可注入的 `CommandRunner` 执行。密码主控通过 `gpg --show-only-session-key` 与 `gpg-agent` 交互，按密文摘要缓存会话密钥，rPGP 解密任务并行读取同一份密文快照。单项写入按路径排队。同步接口只传输密文文件：集合响应含 `generated_at`/`recipients`/`files[{path,etag,size}]`（`etag` 为 64 位小写 sha256 hex 裸值），下载返回原始密文字节并携带带双引号的强 `ETag` 响应头，HEAD 返回相同头无 body；PUT 请求体为原始密文字节，条件经真实请求头 `If-None-Match: *`（新建）/`If-Match: "<etag>"`（覆盖）表达，必须且只能提供一个否则 400，前置不符按 RFC 9110 返回 412 `password-sync-conflict`，超 64 KiB 返回 413 `password-entry-too-large`，成功 200 仅回新 `ETag` 头、响应体为空；内部前缀（`loki-assistant/`）条目不下发且拒绝写入。私钥导出的口令经可选请求头 `X-Loki-Passphrase`（UTF-8）传入，绝不进入日志、审计、通知或错误回显。密钥导出由 `export.rs` 的密钥导出 actor 收敛：后台任务脱离请求生命周期执行（任务超时 120 秒，覆盖电脑端 pinentry 人工输入），请求最多等待 1 秒，命中内存缓存或任务在 1 秒内完成则返回、未决返回 409 `password-key-exporting`；成功结果仅以 `zeroize` 驻内存缓存 5 分钟并由 actor 定时器到期清除；同一时刻只有一个后台任务，并发请求共享其结果。密钥导出属危险操作：命中缓存或发起新后台任务的请求到达与后台任务失败经共享 `NotificationService` 发送系统通知（只含设备标识、时间与中文失败原因），任务未决返回 409 的重复请求不发通知，避免客户端自动重试刷屏；actor 在请求到达（含设备标识）、任务启动、成功/失败（原因码）、缓存写入与过期等状态转换点记 info 日志；`trigger` 后台提交，不改变 HTTP 行为与时延。HTTP 不提供明文密码写入与删除；成功写入以 `loki_services::password_updates` 追加审计记录（action、相对路径、sha256、设备）。明文、私钥 armor 与 GPG 原始错误不得进入日志、通知、状态或发现元数据。测试使用临时目录及进程替身。

HTTP 错误统一返回 HTTP 数字 `status` 和 `error.source/code/message`，不携带 `api_version`；`source` 仅使用 `services`、`emacs`、`business`，`code`、`message` 必须为非空字符串，客户端按 `code` 判断并显示 `message`，不得新增模块专用错误外壳。



## 模块划分

服务层采用单一 Cargo crate，按职责划分 Rust module。`main.rs` 是唯一操作系统进程入口，`Services` 负责组装各模块的内部服务。

## 内部服务

有状态的模块将可变数据定义在模块内部，由 Tokio 任务独占。HTTP handler 和其他模块通过服务句柄向 `mpsc` channel 发送请求，用 `oneshot` 接收响应，使用 `watch` 或 `broadcast` 订阅变化。跨模块调用传递命令和结果，禁止传递可变状态、状态锁或锁守卫。`src/process.rs` 提供进程内请求循环。需要发送响应的请求在入队后由内部服务完成，持久化成功后再更新内存和发布变化。

Slack 为每个已配置的 team 启动独立的请求处理任务。 关注操作按复合会话 ID 路由到对应 team。每个 team 另有独立用户资料任务，有限并发拉取目录与补查，按资料版本合并结果。相同私聊的创建请求合并，目录结果保留拉取期间创建的私聊。共享缓存任务登记、查询和取消下载，文件探测、缓存恢复和扫盘交给后台。下载任务写入半成品，由共享缓存任务按接收顺序处理原件提交和取消。恢复结果按会话校验。昵称以配置为准，消息接口和订阅在生成响应时合并昵称。该任务接收会话查询、发送、订阅等操作，执行 Slack API 请求、接收 WebSocket 事件，并通过通知、告警和 Emacs 的服务句柄发送通知或回传订阅更新。team 内部状态顺序更新，等待外部 I/O 时可继续分发其他请求。移除 team 时退出请求处理并取消相关订阅。

当前已经建立的目录和职责：

```text
src/
├── main.rs              读取配置、绑定 listener、处理 Ctrl-C/SIGTERM
├── lib.rs               crate 模块导出
├── services.rs          Services 组合根和模块路由注册
├── runtime.rs           进程启动配置、启动时间等运行时状态
├── http/
│   └── mod.rs           公共 HTTP server
└── modules/
    ├── health/
    │   ├── mod.rs       健康模块入口和路由挂载
    │   ├── protocol.rs  健康检查和健康日记 DTO
    │   ├── routes.rs    /healthz 与 /health/days 下的查询和同步
    │   └── service.rs   通过 Emacs Health 查询日记并写入测量
    ├── discover/
    │   ├── mod.rs       发现模块入口和路由挂载
    │   ├── model.rs     模块元数据和 API 描述接口
    │   ├── protocol.rs  发现接口响应模型
    │   └── routes.rs    /discover 路由
    ├── status/
    │   ├── mod.rs       状态中心描述与实例导出
    │   ├── model.rs     状态模块、状态项与递归 schema 元数据
    │   ├── registry.rs  编译期状态结构目录
    │   ├── protocol.rs  状态元数据和数据查询响应
    │   ├── routes.rs    /stats/meta 结构查询与 /status 数据查询、订阅
    │   ├── service.rs   实例发布、批量校验与内存状态存储
    │   ├── validation.rs  外部数据按声明 schema 递归校验
    │   └── tests.rs     原子发布、HTTP 和跨模块实例测试
    ├── network/
    │   ├── mod.rs       网络模块描述和导出
    │   ├── config.rs    中转地址和令牌元数据
    │   ├── protocol.rs  网络连接状态值
    │   ├── identity.rs  本地身份校验与随机生成
    │   ├── pairing.rs   绑定邀请、单次消费和设备授权事务
    │   ├── peers.rs     设备绑定校验与配置读写
    │   ├── qr_code.rs   绑定 JSON 二维码的 PNG 与 Base64 编码
    │   ├── routes.rs    绑定邀请与设备管理 HTTP
    │   ├── relay.rs     可注入的中转注册器与 iroh 连接
    │   ├── service.rs   配置处理、启动注册、连接切换与通知
    │   ├── tests.rs     身份、事务、通知与随机端口 relay 测试
    │   └── pairing_tests.rs  并发绑定、重试、过期、HTTP 与真实握手测试
    ├── control_center/
    │   ├── mod.rs       控制中心模块描述和导出
    │   ├── config.rs    登录启动配置元数据
    │   ├── service.rs   提交前 LaunchAgent 同步与落盘失败撤销
    │   └── tests.rs     注入 launchctl 替身的提交与失败测试
    ├── service/
    │   ├── mod.rs       服务自身状态模块入口和发现元数据
    │   ├── service.rs   本机启动时间发布
    │   └── status.rs    service 状态结构声明
    ├── emacs/
    │   ├── mod.rs       Emacs 模块入口、依赖注入和发现元数据
    │   ├── config.rs    EmacsConfig、配置项读取方法与静态配置元数据
    │   ├── protocol.rs  求值、buffer、通知请求响应与协议版本
    │   ├── routes.rs    /emacs 路由
    │   ├── service.rs   可注入进程 gateway 与异步通知处理器
    │   └── tests.rs     gateway 与 HTTP 协议测试
    ├── notification/
    │   ├── mod.rs       通知实例导出、路由挂载与发现元数据
    │   ├── protocol.rs  通用通知、回执与状态模型
    │   ├── routes.rs    /notification 状态与回执路由
    │   ├── service.rs   代码发送接口和应用内跳转封装
    │   ├── tracker.rs   未确认通知缓存、回执状态与容量限制
    │   └── tests.rs     通用发送与共享实例集成测试
    └── config/
        ├── mod.rs       配置模块入口和路由挂载
        ├── model.rs     配置模块、配置项和检查器元数据
        ├── protocol.rs  配置接口响应模型
        ├── routes.rs    /meta 和 /data 路由
        ├── service.rs   生效值解析、来源、用户配置与变化订阅
        ├── executable.rs  按元数据搜索默认可执行文件
        └── storage.rs   ~/.assistant/config.yml 原子读写
├── platform/
│   └── macos/
    ├── mod.rs           macOS 平台能力导出
    ├── launchd.rs       LaunchAgent plist 和 launchctl 管理
    └── notification.rs  通过 URL scheme 转交 macOS 系统通知
macros/
└── src/lib.rs          #[loki_api]、#[loki_config] 与 #[loki_status] 声明过程宏
```

每个业务模块必须独立拥有自己的交互协议和路由。新增模块时，最大努力将实现限制在一个 `src/modules/<module>/` 目录中：

```text
src/modules/<module>/
├── mod.rs                对外入口，提供 router/state 组装
├── protocol.rs           本模块请求、响应、错误码和版本
├── routes.rs             本模块 HTTP handler 和路由
└── service.rs            本模块用例和领域逻辑（需要时建立）
```

只有确实被多个模块复用的运行设施才能放在模块目录之外。后续按实际实现新增以下模块，不提前建立空目录：

| 模块                    | 职责                                                             | 允许依赖                                   |
|-------------------------|------------------------------------------------------------------|--------------------------------------------|
| `runtime`               | 读取 loopback 启动地址、启停、关闭信号和运行代次                 | 标准库、Tokio                              |
| `services`              | 创建并持有所有业务模块，统一注册模块路由                         | `modules/*`、`runtime`                     |
| `http`                  | loopback listener、公共 middleware、请求体限制和 server 生命周期 | `runtime`；不拥有业务协议                  |
| `modules/health`        | 服务健康检查和按日期查询与同步健康日记                           | `runtime`、本模块协议、注入的 Emacs gateway |
| `modules/discover`      | 返回完整模块目录、模块列表和单模块元数据                         | `linkme` 静态模块/API 描述切片             |
| `modules/emacs`         | `emacsclient` gateway、buffer 查询和激活、通知转换、全文捕获     | 本模块 `protocol`、`CommandRunner` trait、配置服务、注入的通知服务 |
| `modules/notification` | 系统通知发送、通用跳转封装和回执状态                           | 本模块 `protocol`、`NotificationLauncher` trait |
| `modules/voice`         | 录音、识别、待确认、取消和失败状态机                             | 本模块 `protocol`、平台音频/识别 trait     |
| `modules/status` | 由业务方设置的通用状态存储与查询 | JSON、进程内 channel |
| `modules/network` | 身份持久化、中转注册和告警 | 配置处理器 trait、注入的告警和通知服务、iroh 适配 |
| `modules/control_center` | 控制中心配置、菜单栏登录启动与失败撤销 | 配置处理器 trait、平台 LaunchAgent 管理器 |
| `modules/password` | 本地 pass 目录配置、条目列表与只读解密 | 本模块 `CommandRunner` trait、配置服务、文件元数据检查 |
| `modules/config`      | 配置模型、配置数据读写和变化订阅                               | 本模块 `model`、`service`、平台存储 trait   |
| `platform/macos`        | 托盘登录启动的 LaunchAgent plist 与 launchctl 管理               | macOS API；不提供业务 HTTP 路由             |

依赖方向固定为：

```text
main ──> runtime ──> Services ──> modules/*
http ──> runtime ──> Services
modules/<module>
├── routes ──> protocol + service
└── service ──> runtime/platform trait
```

`http` 不直接执行 `emacsclient`，业务模块不依赖 SwiftUI 或菜单栏窗口。协议只在所属模块内定义，不建立集中式 `protocol` 目录；跨模块共享字段必须先证明其稳定且确有复用需求。模块描述通过 `linkme` distributed slice 在编译/链接阶段收集，HTTP 请求只读取静态描述并序列化，不调用运行时注册函数。每个 HTTP handler 通过 `#[loki_api(...)]` 统一声明方法、路径、访问范围和必填的挂载状态 `mount`。无状态接口声明 `mount = "()"`。模块 Router 通过 `mount_routes` 安装整组 handler 并应用中间件。`Services::build()` 负责模块组装、配置处理器注入和路由组合，`RuntimeState` 持有它。当前启动配置属于 `runtime`，配置中心使用 `modules/config`，不得新增顶层 `config.rs`。配置模块的业务代码通过 `ConfigService::module_values`、`value` 和 `subscribe_module` 访问配置及变化。

配置读取通过已提交的内存快照响应。记录凭据的读取与更新由专用请求队列串行处理。单项凭据按配置键排队，保存成功后发布变化。中转注册在落盘通知后独立运行。

配置元数据通过 `#[loki_config]` 修饰无参数同步函数，在编译期注册到 `CONFIG_MODULES`。`Executable` 的默认程序名和补充搜索目录由所属模块元数据声明，查找和 `value`/`source` 解析由配置模块实现，客户端不复制路径发现规则。用户设置保存于 `~/.assistant/config.yml`，静态默认值与发现结果不落盘。网络身份和设备绑定写入同一文件的 `_system`，使用配置模块内部的 `Password` 引用。中转令牌、身份私钥和设备绑定凭据由 GPG 加密存储。网络专用条目仅供服务内部调用。配置元数据和 HTTP 接口只提供已登记的用户设置。

配置中心 `modules/config` 只按元数据执行类型校验、引用解析、读写权限、持久化和监控分发。业务模块负责声明结构、数组元素类型、引用及监控处理器，并在本模块实现业务校验和副作用。业务模块 ID、配置键和监控点 ID 只用于查找对应元数据或处理器。禁止在配置中心按具体模块、字段或业务值编写特判。

Emacs 模块的配置集中在 `config.rs` 的 `EmacsConfig`，构造时接收 `Arc<ConfigService>`，每个配置项对应独立异步方法，例如 `emacsclient_path()`。方法每次调用配置中心并返回带 `value`、`source` 的 `ConfigValue`，不缓存属性值；`EmacsService` 持有 `EmacsConfig` 并通过这些方法读取。配置项键、默认值和搜索目录均由该文件维护。`EmacsConfig::metadata()` 是不依赖实例的静态函数，经 `#[loki_config]` 注册，配置中心与 API 发现一样通过编译期目录获取元数据。配置项声明 `remote_access`，配置中心对远端请求按项限制读取、写入和预检，列表过滤本机专用项。

`POST /config/validations` 提供只读配置预检，与保存共用 `ConfigService::validate_value`。`Executable` 必须解析到存在且具有执行权限的普通文件，成功后规范化为绝对路径。校验失败禁止更新内存、YAML 与变化订阅；界面只消费服务端结果。文件系统校验测试使用临时文件，不执行待检查的程序。

进程入口使用 `Services::load()` 读取用户文件后组装服务；`Services::build()`、`ConfigService::new()` 与 `from_registry()` 用于无文件实例。配置存储测试必须使用临时目录，不修改真实用户配置。模块在组装阶段用 `ConfigService::with_change_handler` 注入提交前处理器，完整替换、合并和追加都先等待处理成功再落盘；处理失败返回 `config-change-rejected`，内存、YAML 和订阅均保持不变。处理器通过 `ConfigChange::module_values` 接收本次候选模块快照，可读取旧值，不得递归提交；有外部状态时实现 `rollback`，供处理成功但落盘失败时撤销。写入成功后才更新内存并广播变化，再调用 `committed` 完成连接切换与成功通知；该回调失败只记日志。写入失败应保留原有状态。

`platform/macos::LaunchdManager` 只管理用户级 `LaunchAgent`，通过独立参数调用 `/bin/launchctl`，不经过 shell。测试必须注入 `CommandRunner`，不得在单元测试中操作真实用户的 launchd；托盘的系统设置由上层显式触发。services 自身使用 Homebrew services，由根目录 Makefile 调用 `scripts/homebrew-service.py` 管理，本机 formula 模板为 `services/homebrew/loki-assistant-services.rb.in`；不得恢复 Rust CLI 自管 services LaunchAgent。`modules/control_center` 拥有 `control-center.center_auto_start` 元数据及处理器，在配置提交时调用 `set_login_startup` 同步托盘登录启动，模块构造和服务启动不自动操作 launchd；Emacs 只提交配置。

`Services` 创建并持有 `Arc<notification::NotificationService>`，创建 `emacs::Module` 时通过 `Arc::clone` 注入通知和状态实例。通知模块直接导出 `NotificationService`，发送、状态查询、回执和路由均通过该实例调用，不另设 `Module` 包装或 `service()` 取用入口。`EmacsService` 保存该 `Arc<NotificationService>` 引用，不得自行创建通知服务或平台发送器。Emacs 通知上报入口保留 `POST /emacs/receiver/notification`：本模块负责把可选 buffer 转成 `/emacs/activate` 回调路径，未收到 `app` 或收到 `null` 时补为 `emacs`（图标由 center 按应用标识从内置资源读取），再调用通知服务发送；不在发送期间连接 Emacs。

`modules/notification` 拥有通用 `NotificationRequest`、代码发送接口、应用内跳转封装、回执与状态。它通过可注入的 `NotificationLauncher` 调用 `/usr/bin/open -g`，使用 `loki-assistant://notification/show` 转交 App；将业务提供的本机服务路径包装成 `loki-assistant://notification/activate` 导航 URL，不解释 buffer。通用路由为 `POST /notification`、`GET /notification/{id}`、`PUT /notification/{id}/receipt` 和 `POST /notification/retries`；旧 Emacs 路由只代理同一份状态。单元测试注入 fake，不发送真实通知。

系统通知先以随机 `notification_id` 写入 `~/.cache/assistant/notification` ，再转交托盘；成功回执移除缓存并确认，失败回执保留未确认记录。由 `main.rs` 显式调度待确认通知恢复和重试，托盘就绪时通过本机补发路由唤醒同一任务。自定义 Emacs 模块通知处理器沿用各自的返回值。

`POST /emacs/activate` 执行点击后的业务跳转：无 buffer 时通过独立参数打开 Emacs；有 buffer 时通过现有 gateway 定位存活目标并聚焦图形 frame，不自动启动新 daemon，不创建同名空 buffer。App 只解包通用导航 URL 并回调 services，不直接执行 Emacs 激活。

`POST /emacs/apps/open` 以必填查询参数 `app` 选择固定应用入口，当前支持 `config`。应用标识不作为 Lisp 执行；由 `EmacsService` 通过现有 gateway 完成应用加载、图形 frame 选择和聚焦，Mac 客户端只发送业务请求。未知应用或目标 Emacs 缺少对应 feature 时返回 404 `app-not-found`，客户端展示服务端说明。

服务入口在写入 pfile 前获取 `ServiceInstanceLock`，运行期间持有 `~/.assistant/service.lock`，进程退出时释放。文件锁测试使用临时目录，不操作真实用户的服务锁。

## Rust 约定

- 使用 Cargo 管理 crate，源码和注释中的面向用户文本使用中文，代码标识符保留英文。
- 业务模块通过 trait 依赖平台能力，便于在没有 macOS 资源或 Emacs server 时测试。
- 外部进程调用必须分别传递参数，不经 shell 拼接用户输入；超时、退出码和标准错误需要转换为服务层错误。
- 运行时状态和关闭流程由服务层持有；HTTP handler 不执行长时间阻塞操作。
- 新增目录应与实际实现同步，禁止提前建立空模块。

## 检查

在 `services/` 目录执行 `cargo fmt --check` 和 `cargo test --workspace`。修改跨模块协议时，同时检查 `docs/control-center-services.org` 及调用方；纯文档变更不增加实现测试。

网络身份只在缺失时通过系统随机源生成，以 `0600` 权限原子保存；损坏或公私钥不匹配时禁止覆盖。生成身份通过共享通知服务发送，注册失败通过共享告警服务报告。私钥和令牌不得进入告警、通知、日志或 HTTP 元数据。旧的固定测试身份、验证 CLI 和手机验证桥接已删除；真实 relay 测试仅使用本机随机端口与临时身份。

`StatusService` 由 `Services` 创建并共享；状态值由业务模块通过 Rust 接口发布，不在 status 模块内拉取业务值。Emacs 通过业务入口 `POST /emacs/receiver/status` 上报，由 EmacsService 使用注入的共享 StatusService 发布 `emacs/runtime`，网络模块发布 `network/my`；禁止恢复 Emacs 模块私有的状态存储。`GET /status` 提供快照与可选 SSE 订阅，首快照和订阅登记在状态任务内原子完成，批量提交后才通知订阅者。订阅沿用查询的远端过滤规则，仅推送变化的可见快照。网络令牌从配置中心读取，地址与令牌都非空才注册；任意一项缺失视为未配置，不读取环境令牌，不创建 Homebrew 服务环境文件。

状态发布方必须在构造时接收并持有 `Arc<StatusService>` 字段，通过 `self.status.publish` / `self.status.publish_many` 调用实例方法。实例只由 `Services` 组合根创建，再经 `Arc::clone` 注入；业务模块不得自行创建独立实例，不使用全局或静态状态。查询路由挂载组合根持有的同一实例。

状态结构由业务模块自己的 `status.rs` 定义，通过 `#[loki_status]` 注册无参数同步 `StatusModuleMetadata` 函数。`modules/status/model.rs` 定义递归 schema，`registry.rs` 仅聚合静态声明，`GET /stats/meta` 返回完整目录；元数据不依赖运行时值或业务实例，不在状态中心硬编码各业务结构，不包含用户身份或令牌。静态声明目录与每个 StatusService 实例持有的运行状态相互独立。通过 `StatusItemMetadata::new` 声明的状态项默认允许绑定设备读取，`local_only()` 可关闭。未声明的状态仅供本机读取。状态中心按项过滤远端元数据和快照，并校验单项与嵌套路径。状态上报仅供本机调用。

HTTP 业务上报必须调用注入实例的 `publish_many_validated`，按状态元数据严格校验类型、必填、可空、枚举与嵌套结构，拒绝未知状态项和对象字段。校验整个批次后才写入，失败返回 400 `invalid-request` 和字段路径，不能回显提交值，不得改变已有数据或更新时间。Rust 内部发布仍通过持有实例的 `publish` / `publish_many`。
