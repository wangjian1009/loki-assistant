.DEFAULT_GOAL := help

PROJECT_ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
BUILD_DIR ?= $(PROJECT_ROOT)/apps/center/mac/.build
RELEASE_BUILD_DIR ?= $(BUILD_DIR)/release
TEST_BUILD_DIR ?= $(BUILD_DIR)/tests
CONFIG ?= Debug
CMAKE ?= cmake
CTEST ?= ctest
CARGO ?= cargo
BREW ?= brew
OPEN ?= open
EMACSCLIENT ?= emacsclient
LOCAL_BIN ?= $(HOME)/.local/bin
ORG_DAILY_TARGET := $(PROJECT_ROOT)/apps/org-daily/target
ORG_DAILY_DIST := $(PROJECT_ROOT)/dist/org-daily
XBLOOM_MANIFEST := $(PROJECT_ROOT)/apps/xbloom/Cargo.toml
XBLOOM_TARGET := $(PROJECT_ROOT)/apps/xbloom/target
XBLOOM_APP_DIR ?= $(HOME)/app/xbloom
XBLOOM_LIBRARY_DIR ?= $(HOME)/library/xbloom
HARMONY_ASSISTANT_DIR := $(PROJECT_ROOT)/harmony/assistant
WEBDAV_PLATFORM ?= linux/amd64
WEBDAV_LINUX_OUTPUT ?= $(PROJECT_ROOT)/.build/webdav/$(subst /,-,$(WEBDAV_PLATFORM))

.PHONY: emacs-deps emacs-load emacs-test emacs-config emacs-devices chrome-build chrome-test export-resources
.PHONY: relay-image webdav-build webdav-linux-build webdav-test harmony-test install org-daily-build org-daily-test xbloom-build xbloom-test

.PHONY: help configure build test test-mac services-test services-fmt services-run install-service uninstall-service start-service stop-service restart-service service-status run restart-center xcode release deploy harmony-help harmony-deps harmony-check-sdk harmony-build harmony-install harmony-run harmony-deploy harmony-devices harmony-clean clean

help:
	@printf '%s\n' \
	  'make configure       生成 Mac 菜单栏应用 Xcode 工程' \
	  'make build           构建 Mac 菜单栏应用（默认 Debug）' \
	  'make run             构建并启动 Mac 菜单栏应用' \
	  'make restart-center  重建并重启 Mac 菜单栏应用' \
	  'make xcode           生成并打开 Xcode 工程' \
	  'make test            执行 Mac XCTest、services Rust 和 Chrome 插件测试' \
	  'make test-mac        构建并执行 Mac XCTest' \
	  'make emacs-config    打开 Emacs 服务配置管理界面' \
	  'make emacs-devices   打开 Emacs 已绑定设备管理界面' \
	  'make chrome-build    构建 Chrome 插件' \
	  'make chrome-test     构建并执行 Chrome 插件测试' \
	  'make org-daily-build 构建 Org-roam 日记查询命令行程序' \
	  'make install         构建并安装 org-daily 和 xbloom 命令行程序' \
	  'make org-daily-test  执行 Org-roam 日记查询测试' \
	  'make xbloom-build    构建 xBloom 命令行程序' \
	  'make xbloom-test     执行 xBloom 配方导出和设备控制测试' \
	  'make export-resources  从公共母版统一导出 macOS、HarmonyOS 和 Chrome 等平台资源' \
	  'make services-test   执行 services Rust 测试' \
	  'make services-fmt    检查 services Rust 格式' \
	  'make services-run    运行 services 本地服务' \
	  'make relay-image     构建 ECS 使用的固定版本 iroh-relay Docker 镜像' \
	  'make webdav-build    构建独立 WebDAV 节点' \
	  'make webdav-linux-build 导出 Linux WebDAV 二进制，可指定 WEBDAV_PLATFORM=linux/arm64' \
	  'make webdav-test     测试独立 WebDAV 节点' \
	  'make install-service 构建并注册 services 到 brew services' \
	  'make uninstall-service 停止并卸载 services Homebrew formula' \
	  'make start-service   通过 brew services 启动 services' \
	  'make stop-service    通过 brew services 停止 services' \
	  'make restart-service 重建、更新并重启 services Homebrew 服务' \
	  'make service-status  查询 brew services 中的 services 状态' \
	  'make emacs-deps      安装 Emacs 包声明的依赖' \
	  'make emacs-load      安装缺失依赖并通过 emacsclient 重新加载 Emacs 包' \
	  'make emacs-test      通过 emacsclient 执行 Emacs ERT 测试' \
	  'make release         构建 Release Mac 菜单栏应用' \
	  'make deploy          检查 HarmonyOS 真机，构建、安装并启动' \
	  'make harmony-deps    检查 SDK 并安装 HarmonyOS 工程依赖' \
	  'make harmony-check-sdk 检查 HarmonyOS SDK 安装' \
	  'make harmony-build   构建 HarmonyOS 手机应用并使用 OrgTasksDebug 签名，可指定 PRODUCT=public 构建不含 Dy 的商店变体' \
	  'make harmony-test    检查并测试 HarmonyOS 应用层与 Rust 网络模块' \
	  'make harmony-install 构建并安装 HarmonyOS 手机应用' \
	  'make harmony-run     启动 HarmonyOS 手机应用，可指定 PAGE=Devices、PAGE=Index,Settings 和 HTTP_API_ENABLED=true/false' \
	  'make harmony-deploy  同 make deploy，检查真机后构建、安装并启动' \
	  'make harmony-devices 查看 HarmonyOS hdc 设备' \
	  'make harmony-clean   清理 HarmonyOS 构建产物' \
	  'make pages           从 docs 下的 Org 源生成 GitHub Pages 使用的 HTML' \
	  'make clean           清理构建产物' \
	  '' \
	  '可覆盖变量：CONFIG BUILD_DIR RELEASE_BUILD_DIR TEST_BUILD_DIR CMAKE CTEST CARGO BREW OPEN EMACSCLIENT LOCAL_BIN XBLOOM_APP_DIR XBLOOM_LIBRARY_DIR DEVECO_HOME HDC_TARGET'

emacs-deps:
	"$(EMACSCLIENT)" --eval "(progn \
	  (require 'package) \
	  (unless package--initialized (package-initialize)) \
	  (let* ((requirements (with-temp-buffer \
	                         (insert-file-contents \"$(PROJECT_ROOT)/emacs/loki-assistant.el\") \
	                         (package-desc-reqs (package-buffer-info)))) \
	         (missing (seq-remove (lambda (requirement) (apply #'package-installed-p requirement)) \
	                              requirements))) \
	    (when missing \
	      (let ((package-archives (copy-tree package-archives))) \
	        (unless (assoc \"nongnu\" package-archives) \
	          (push '(\"nongnu\" . \"https://elpa.nongnu.org/nongnu/\") package-archives)) \
	        (when (and (assq 'agent-shell missing) (not (assoc \"melpa\" package-archives))) \
	          (push '(\"melpa\" . \"https://melpa.org/packages/\") package-archives)) \
	        (package-read-all-archive-contents) \
	        (package-download-transaction \
	         (or (ignore-errors (package-compute-transaction nil missing)) \
	             (progn \
	               (package-refresh-contents) \
	               (package-compute-transaction nil missing)))) \
	        (dolist (requirement missing) \
	          (unless (apply #'package-installed-p requirement) \
	            (error \"Emacs 依赖安装失败：%s\" (car requirement))))))) \
	  t)"

emacs-load: emacs-deps
	"$(EMACSCLIENT)" --eval "(progn \
	  (let ((directory \"$(PROJECT_ROOT)/emacs\")) \
	    (setq load-path (cons directory (delete directory load-path)))) \
	  (let ((directory \"$(PROJECT_ROOT)/ledger\")) \
	    (setq load-path (cons directory (delete directory load-path)))) \
	  (dolist (feature '(loki-ledger-tests loki-ledger-classify loki-ledger-investment loki-ledger-pricedb loki-ledger-xueqiu loki-ledger-bill loki-ledger-mode loki-ledger ob-hledger-tests ob-hledger loki-assistant-llm-usage-tests loki-assistant-llm-usage loki-assistant-slack-chat-tests loki-assistant-devices-tests loki-assistant-devices loki-assistant-xbloom-service-tests loki-assistant-xbloom-service loki-assistant-xbloom loki-assistant-health-tests loki-assistant-health loki-assistant-daily-blocks loki-assistant-daily loki-assistant-elfeed-tests loki-assistant-elfeed loki-assistant-doc-tests loki-assistant-read-later loki-assistant-doc loki-assistant-capture-tests loki-assistant-capture loki-assistant-edna-tests loki-assistant-edna loki-assistant-monitor-tests loki-assistant-config-tests loki-assistant-monitor loki-assistant-command-menu loki-assistant)) \
	    (when (featurep feature) (unload-feature feature t))) \
	  (require 'loki-assistant) \
	  (require 'ob-hledger) \
	  (require 'loki-ledger) \
	  (when (featurep 'loki-assistant-config) \
	    (load \"$(PROJECT_ROOT)/emacs/loki-assistant-config.el\" nil t)) \
	  (require 'loki-assistant-config) \
	  (require 'loki-assistant-doc) \
	  (require 'loki-assistant-read-later) \
	  (require 'loki-assistant-xbloom-service) \
	  (require 'loki-assistant-devices) \
	  (require 'loki-assistant-llm-usage) \
	  (when (featurep 'loki-assistant-agent-shell) \
	    (load \"$(PROJECT_ROOT)/emacs/loki-assistant-agent-shell.el\" nil t)) \
	  (when (featurep 'loki-assistant-agent-shell-history) \
	    (load \"$(PROJECT_ROOT)/emacs/loki-assistant-agent-shell-history.el\" nil t)) \
	  (when (featurep 'loki-assistant-mail) \
	    (load \"$(PROJECT_ROOT)/emacs/loki-assistant-mail.el\" nil t)) \
	  (if (featurep 'loki-assistant-slack-chat) \
	      (load \"$(PROJECT_ROOT)/emacs/loki-assistant-slack-chat.el\" nil t) \
	    (require 'loki-assistant-slack-chat)))"

emacs-config: emacs-load
	"$(EMACSCLIENT)" --eval "(progn \
	  (loki-assistant-config) \
	  t)"

emacs-devices: emacs-load
	"$(EMACSCLIENT)" --eval "(progn \
	  (loki-assistant-devices) \
	  t)"

emacs-test: org-daily-build emacs-load
	"$(EMACSCLIENT)" --eval "(let ((monitor-enabled loki-assistant-monitor-mode)) \
	  (unwind-protect \
	      (progn \
	        (loki-assistant-monitor-mode -1) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-doc-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-elfeed-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-health-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-xbloom-service-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-config-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-devices-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-monitor-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-llm-usage-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/emacs/loki-assistant-slack-chat-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/ledger/ob-hledger-tests.el\" nil t) \
	        (load \"$(PROJECT_ROOT)/ledger/loki-ledger-tests.el\" nil t) \
	        (let ((stats (ert-run-tests-batch '(or \"^ob-hledger-test-\" \"^loki-ledger-test-\" \"^loki-assistant-llm-usage-test-\" \"^loki-assistant-test-\" \"^loki-assistant-config-test-\" \"^loki-assistant-devices-test-\" \"^loki-assistant-monitor-test-\" \"^loki-assistant-doc-test-\" \"^loki-assistant-elfeed-test-\" \"^loki-assistant-health-test-\" \"^loki-assistant-xbloom-service-test-\" \"^loki-assistant-slack-chat-test-\"))) \
	              (edna-stats \
	               (when (require 'org-edna nil t) \
	                 (load \"$(PROJECT_ROOT)/emacs/loki-assistant-edna-tests.el\" nil t) \
	                 (ert-run-tests-batch \"^loki-assistant-edna-test-\"))) \
	              (agent-shell-stats \
	               (when (require 'agent-shell nil t) \
	                 (load \"$(PROJECT_ROOT)/emacs/loki-assistant-agent-shell-tests.el\" nil t) \
	                 (ert-run-tests-batch \"^loki-assistant-agent-shell-\")))) \
	          (if (zerop (+ (ert-stats-completed-unexpected stats) \
	                        (if edna-stats (ert-stats-completed-unexpected edna-stats) 0) \
	                        (if agent-shell-stats (ert-stats-completed-unexpected agent-shell-stats) 0))) \
	              (format \"通过 %d 项 Emacs 测试\" \
	                      (+ (ert-stats-total stats) (if edna-stats (ert-stats-total edna-stats) 0) \
	                         (if agent-shell-stats (ert-stats-total agent-shell-stats) 0))) \
	            (error \"Emacs 测试失败\")))) \
	    (when monitor-enabled (loki-assistant-monitor-mode 1))))"

chrome-build:
	npm --prefix "$(PROJECT_ROOT)/chrome-plugin" run build

chrome-test:
	npm --prefix "$(PROJECT_ROOT)/chrome-plugin" test

org-daily-build:
	"$(CARGO)" build --locked --release --manifest-path "$(PROJECT_ROOT)/apps/org-daily/Cargo.toml" --target-dir "$(ORG_DAILY_TARGET)"
	@mkdir -p "$(PROJECT_ROOT)/dist"
	@set -eu; temporary=$$(mktemp "$(ORG_DAILY_DIST).XXXXXX"); \
	  trap 'rm -f "$$temporary"' EXIT; \
	  install -m 755 "$(ORG_DAILY_TARGET)/release/org-daily" "$$temporary"; \
	  mv -f "$$temporary" "$(ORG_DAILY_DIST)"

xbloom-build:
	"$(CARGO)" build --locked --release --manifest-path "$(XBLOOM_MANIFEST)" --target-dir "$(XBLOOM_TARGET)"

install: org-daily-build xbloom-build
	@set -eu; \
	  for link in "$(LOCAL_BIN)/org-daily" "$(LOCAL_BIN)/xbloom" "$(XBLOOM_LIBRARY_DIR)"; do \
	    if [ -e "$$link" ] && [ ! -L "$$link" ]; then \
	      printf '%s\n' "$$link 已存在且不是符号链接" >&2; exit 1; \
	    fi; \
	  done; \
	  executable="$(XBLOOM_APP_DIR)/xbloom"; \
	  if [ -L "$$executable" ] || { [ -e "$$executable" ] && [ ! -f "$$executable" ]; }; then \
	    printf '%s\n' "$$executable 已存在且不是普通文件" >&2; exit 1; \
	  fi; \
	  mkdir -p "$(LOCAL_BIN)" "$(XBLOOM_APP_DIR)" "$$(dirname "$(XBLOOM_LIBRARY_DIR)")"; \
	  temporary=$$(mktemp "$(XBLOOM_APP_DIR)/.xbloom.XXXXXX"); \
	  trap 'rm -f "$$temporary"' EXIT; \
	  install -m 755 "$(XBLOOM_TARGET)/release/xbloom" "$$temporary"; \
	  mv -f "$$temporary" "$$executable"; \
	  app_dir=$$(cd "$(XBLOOM_APP_DIR)" && pwd -P); \
	  ln -sfn "$(ORG_DAILY_DIST)" "$(LOCAL_BIN)/org-daily"; \
	  ln -sfn "$$app_dir/xbloom" "$(LOCAL_BIN)/xbloom"; \
	  ln -sfn "$(PROJECT_ROOT)/library/xbloom" "$(XBLOOM_LIBRARY_DIR)"

org-daily-test:
	"$(CARGO)" test --locked --manifest-path "$(PROJECT_ROOT)/apps/org-daily/Cargo.toml"

xbloom-test:
	"$(CARGO)" test --locked --manifest-path "$(XBLOOM_MANIFEST)" --target-dir "$(XBLOOM_TARGET)"

export-resources:
	python3 "$(PROJECT_ROOT)/scripts/export-resources.py"

configure:
	"$(CMAKE)" -S "$(PROJECT_ROOT)/apps/center/mac" -B "$(BUILD_DIR)" -G Xcode -DBUILD_TESTING=ON

build: configure
	"$(CMAKE)" --build "$(BUILD_DIR)" --config "$(CONFIG)"

test: test-mac services-test chrome-test

test-mac:
	"$(CMAKE)" -S "$(PROJECT_ROOT)/apps/center/mac" -B "$(TEST_BUILD_DIR)" -G Xcode -DBUILD_TESTING=ON -DLOKI_APP_BUNDLE_IDENTIFIER=cc.loki-assistant.center.testhost -DLOKI_APP_DISPLAY_NAME=LokiAssistantTests -DLOKI_APP_URL_SCHEME=loki-assistant-testhost -DLOKI_APP_REGISTER_MAILTO=OFF
	"$(CMAKE)" --build "$(TEST_BUILD_DIR)" --config "$(CONFIG)"
	"$(CTEST)" --test-dir "$(TEST_BUILD_DIR)" -C "$(CONFIG)" --output-on-failure

services-test:
	"$(CARGO)" test --workspace --manifest-path "$(PROJECT_ROOT)/services/Cargo.toml"

services-fmt:
	"$(CARGO)" fmt --manifest-path "$(PROJECT_ROOT)/services/Cargo.toml" -- --check

services-run:
	"$(CARGO)" run --manifest-path "$(PROJECT_ROOT)/services/Cargo.toml"

webdav-build:
	"$(CARGO)" build --locked --release --manifest-path "$(PROJECT_ROOT)/services/webdav/Cargo.toml"

webdav-linux-build:
	docker buildx build --platform "$(WEBDAV_PLATFORM)" --target binary \
	  --output "type=local,dest=$(WEBDAV_LINUX_OUTPUT)" \
	  -f "$(PROJECT_ROOT)/services/webdav/Dockerfile" "$(PROJECT_ROOT)"

webdav-test:
	"$(CARGO)" test --locked --manifest-path "$(PROJECT_ROOT)/services/webdav/Cargo.toml"

relay-image:
	python3 "$(PROJECT_ROOT)/scripts/build-relay-image.py"

install-service:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" install --brew "$(BREW)" --cargo "$(CARGO)"

uninstall-service:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" uninstall --brew "$(BREW)" --cargo "$(CARGO)"

start-service:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" start --brew "$(BREW)" --cargo "$(CARGO)"

stop-service:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" stop --brew "$(BREW)" --cargo "$(CARGO)"

restart-service:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" restart --brew "$(BREW)" --cargo "$(CARGO)"

service-status:
	python3 "$(PROJECT_ROOT)/scripts/homebrew-service.py" status --brew "$(BREW)" --cargo "$(CARGO)"

run: build
	"$(OPEN)" "$(BUILD_DIR)/$(CONFIG)/LokiAssistant.app"

restart-center: build
	@for center_pid in $$(pgrep -x LokiAssistant 2>/dev/null || true); do \
	  kill "$$center_pid" 2>/dev/null || true; \
	done
	@sleep 1
	"$(OPEN)" -n "$(BUILD_DIR)/$(CONFIG)/LokiAssistant.app"

xcode: configure
	"$(OPEN)" "$(BUILD_DIR)/LokiAssistant.xcodeproj"

release:
	"$(CMAKE)" -S "$(PROJECT_ROOT)/apps/center/mac" -B "$(RELEASE_BUILD_DIR)" -G Xcode -DBUILD_TESTING=OFF
	"$(CMAKE)" --build "$(RELEASE_BUILD_DIR)" --config Release

harmony-help:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" help

harmony-deps:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" deps

harmony-check-sdk:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" check-sdk

harmony-build:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" build

harmony-test:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" test

harmony-install:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" install

harmony-run:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" run

deploy: harmony-deploy

harmony-deploy:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" deploy

harmony-devices:
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" devices

harmony-clean:
	@if [ -f "$(TEST_BUILD_DIR)/CMakeCache.txt" ]; then \
	  "$(CMAKE)" --build "$(TEST_BUILD_DIR)" --config "$(CONFIG)" --target clean; \
	fi
	$(MAKE) -C "$(HARMONY_ASSISTANT_DIR)" clean

pages:
	pandoc -f org -t html -s --metadata lang=zh-CN -o docs/privacy-policy.html docs/privacy-policy.org
	pandoc -f org -t html -s --metadata lang=zh-CN -o docs/user-agreement.html docs/user-agreement.org

clean:
	@if [ -f "$(BUILD_DIR)/CMakeCache.txt" ]; then \
	  "$(CMAKE)" --build "$(BUILD_DIR)" --config "$(CONFIG)" --target clean; \
	fi
	@if [ -f "$(RELEASE_BUILD_DIR)/CMakeCache.txt" ]; then \
	  "$(CMAKE)" --build "$(RELEASE_BUILD_DIR)" --config Release --target clean; \
	fi
