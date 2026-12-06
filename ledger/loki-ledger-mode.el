;;; loki-ledger-mode.el --- 年度 Org 账单操作入口 -*- lexical-binding: t; -*-

;;; Code:

(autoload 'loki-ledger-import-xueqiu "loki-ledger-xueqiu"
  "下载已确认的雪球基金订单并写入当前年度 Org 账单缓冲区。" t)

(defun loki-ledger-menu (&optional prefix)
  "打开账单快捷菜单，将 PREFIX 传给选中的命令。"
  (interactive "P")
  (when (eq (read-char-choice "账单操作  [x] 导入雪球基金  [q] 退出 " '(?x ?q)) ?x)
    (let ((current-prefix-arg prefix))
      (call-interactively #'loki-ledger-import-xueqiu))))

;;;###autoload
(define-minor-mode loki-ledger-mode
  "为年度 Org 账单提供记账命令的快捷键。"
  :group 'loki-ledger
  :lighter " 账单"
  :keymap (list (cons (kbd "C-c x") #'loki-ledger-menu)))

(provide 'loki-ledger-mode)

;;; loki-ledger-mode.el ends here
