# ledger 目录约定

本目录维护 hledger 记账工具链，供 org-roam 记账体系（账单、财报）消费；只放代码，不放账本数据。

## 命名与编码

- `ob-hledger` 是通用 org-babel 语言扩展，feature 与函数沿用 org 生态的 `ob-`、`org-babel-*:hledger` 惯例命名，不使用 `loki-assistant-` 前缀（参照 `emacs/AGENTS.md` 中 Edna 动作命名的豁免先例）；内部辅助函数使用 `ob-hledger--` 前缀。
- 记账查询使用 `loki-ledger-` 前缀。
- 文件启用 `lexical-binding`；注释、docstring 与面向用户的报错文本使用中文；`ob-hledger.el` 的 GPL 许可头与上游署名保持英文原样。

## 查询函数的稳定性

- 保持 `loki-ledger-calc` 的调用接口和查询行为稳定。修改该函数前，先向用户说明方案及其对现有账单和财报的影响，取得明确确认后再实施。
- 报表项目的账户前缀由 Org 表格的 `#+TBLFM` 处理。`loki-ledger-calc` 根据传入的账户查询计算结果。

## 数据边界

- 账本、账单与财报数据在 org-roam（`~/workspace/org-roam/finance/`），本目录代码不得内嵌账本内容。
- 代码可以默认指向 org-roam 的账本目录（`defcustom`，可定制），但必须允许测试以参数或变量覆盖，测试不触碰真实账本。

## 验证

- 修改 Elisp 后通过 `make emacs-load`（`emacsclient --eval`）在正在运行的 Emacs 中验证加载，不得使用 `emacs` 或 `emacs --batch`。
- 测试纳入 `make emacs-test`；执行类测试依赖本机 `hledger` 二进制，测试内用 `skip-unless` 门控，不使用 Makefile 门控块。
