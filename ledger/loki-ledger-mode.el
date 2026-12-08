;;; loki-ledger-mode.el --- 年度 Org 账单操作入口 -*- lexical-binding: t; -*-

;;; Code:

(require 'cl-lib)

(autoload 'loki-ledger-import-xueqiu "loki-ledger-xueqiu"
  "下载已确认的雪球基金订单并写入当前年度 Org 账单缓冲区。" t)

(autoload 'loki-ledger-import-bill "loki-ledger-bill"
  "从 hledger 导出文件替换当前年度账单中对应月份的分录。" t)

(autoload 'loki-ledger-update-pricedb "loki-ledger-pricedb"
  "按持仓更新当前年度账单的价格。" t)

(autoload 'loki-ledger-classify-start "loki-ledger-classify"
  "手动分类当前年度账单的支出分录。" t)

(autoload 'loki-ledger-project-profit "loki-ledger-investment")
(autoload 'loki-ledger--investment-recalculate "loki-ledger-investment")

(defun loki-ledger--recalculate-table (recalculate &rest args)
  "对项目盈亏表批量取数，其他表格按原方式重算。"
  (if (and (org-at-table-p)
           (cl-some (lambda (formula)
                      (string-search "(loki-ledger-project-profit " (cdr formula)))
                    (org-table-get-stored-formulas)))
      (apply #'loki-ledger--investment-recalculate recalculate args)
    (apply recalculate args)))

(with-eval-after-load 'org-table
  (advice-add 'org-table-recalculate :around #'loki-ledger--recalculate-table))

(defun loki-ledger-menu (&optional prefix)
  "打开账单快捷菜单，将 PREFIX 传给选中的命令。"
  (interactive "P")
  (let ((current-prefix-arg prefix))
    (pcase (read-char-choice "账单操作  [i] 导入账单文件  [x] 导入雪球基金  [p] 更新价格  [c] 分类支出  [q] 退出 "
                             '(?i ?x ?p ?c ?q))
      (?i (call-interactively #'loki-ledger-import-bill))
      (?x (call-interactively #'loki-ledger-import-xueqiu))
      (?p (call-interactively #'loki-ledger-update-pricedb))
      (?c (call-interactively #'loki-ledger-classify-start)))))

;;;###autoload
(define-minor-mode loki-ledger-mode
  "为年度 Org 账单提供记账命令的快捷键。"
  :group 'loki-ledger
  :lighter " 账单"
  :keymap (list (cons (kbd "C-c x") #'loki-ledger-menu)
                (cons (kbd "C-z") #'undo-only)))

(provide 'loki-ledger-mode)

;;; loki-ledger-mode.el ends here
