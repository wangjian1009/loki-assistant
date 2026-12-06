;;; loki-ledger-bill.el --- 年度 Org 账单通用操作 -*- lexical-binding: t; -*-

;;; Code:

(require 'loki-ledger)
(require 'ob-tangle)

(defun loki-ledger--bill-year ()
  "返回当前年度 Org 账单的年份，其他缓冲区返回 nil。"
  (when (and buffer-file-name (derived-mode-p 'org-mode))
    (save-match-data
      (let ((name (file-name-nondirectory buffer-file-name))
            (case-fold-search nil))
        (when (string-match "\\`\\([0-9]\\{4\\}\\)-账单\\.org\\(?:\\.gpg\\)?\\'" name)
          (match-string 1 name))))))

(defun loki-ledger--bill-journal (year)
  "从当前账单展开 YEAR 对应的 hledger 内容。"
  (let* ((outputs (org-babel-tangle-collect-blocks "^hledger$"))
         (output (assoc (expand-file-name (format "%s.ledger" year)
                                         loki-ledger-journal-directory)
                        outputs)))
    (unless output
      (user-error "当前账单没有生成 %s.ledger 的 hledger 块" year))
    (with-temp-buffer
      (dolist (spec (cdr output))
        (org-babel-spec-to-string (cdr spec)))
      (buffer-string))))

(defun loki-ledger--bill-process (input program &rest args)
  "以 INPUT 为标准输入运行 PROGRAM 和 ARGS，返回其输出。"
  (let ((environment process-environment)
        (search-path exec-path))
    (with-temp-buffer
      (let* ((process-environment environment)
             (exec-path search-path)
             (process (make-process :name program :command (cons program args)
                                    :buffer (current-buffer) :connection-type 'pipe
                                    :coding 'utf-8-unix :noquery t :sentinel #'ignore)))
        (unwind-protect
            (progn
              (condition-case err
                  (progn
                    (process-send-string process input)
                    (process-send-eof process))
                (error
                 (when (process-live-p process)
                   (signal (car err) (cdr err)))))
              (while (accept-process-output process))
              (let ((output (string-trim (buffer-string))))
                (unless (and (eq (process-status process) 'exit)
                             (zerop (process-exit-status process)))
                  (error "%s 执行失败（%s）\n%s" program (process-exit-status process) output))
                output))
          (delete-process process))))))

(defun loki-ledger--bill-place-entry (entry year)
  "按 ENTRY 的日期将分录插入 YEAR 账单的月份块。"
  (let* ((date (alist-get 'date entry))
         (months ["January" "February" "March" "April" "May" "June"
                  "July" "August" "September" "October" "November" "December"])
         (case-fold-search t))
    (unless (and (stringp date)
                 (string-match (concat "\\`" year
                                       "-\\(0[1-9]\\|1[0-2]\\)-[0-9]\\{2\\}\\'") date))
      (error "分录日期不属于 %s 年账单" year))
    (let* ((month (aref months (1- (string-to-number (match-string 1 date)))))
           (head (org-babel-find-named-block month)))
      (unless head
        (user-error "当前账单缺少 %s 块" month))
      (goto-char head)
      (unless (looking-at-p "[ \t]*#\\+begin_src[ \t]+hledger\\_>")
        (user-error "%s 块不是 hledger 源码块" month))
      (forward-line 1)
      (let* ((start (point))
             (end (save-excursion
                    (unless (re-search-forward "^[ \t]*#\\+end_src\\b" nil t)
                      (user-error "%s 块缺少结束标记" month))
                    (line-beginning-position)))
             (indent (save-excursion
                       (if (re-search-forward "^\\([ \t]*\\)\\S-" end t)
                           (match-string-no-properties 1)
                         "  ")))
             (date-line (concat "^" (regexp-quote indent)
                                "\\([0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\}\\)"
                                "\\(?:[ \t=*]\\|$\\)"))
             (previous (alist-get 'previous entry))
             (text (replace-regexp-in-string "^" indent (alist-get 'text entry) t t)))
        (if previous
            (let ((regexp (concat "^" (regexp-quote (replace-regexp-in-string "^" indent previous t t)) "$"))
                  (case-fold-search nil))
              (unless (re-search-forward regexp end t)
                (error "%s 月份块找不到待更新的 %s 分录" month date))
              (when (save-excursion (save-match-data (re-search-forward regexp end t)))
                (error "%s 月份块存在重复的 %s 分录" month date))
              (replace-match text t t))
          (while (and (re-search-forward date-line end 'move)
                      (not (string< date (match-string-no-properties 1)))))
          (beginning-of-line)
          (when (and (> (point) start)
                     (save-excursion (forward-line -1) (not (looking-at-p "[ \t]*$"))))
            (insert "\n"))
          (insert text "\n")
          (unless (looking-at-p "[ \t]*#\\+end_src\\b")
            (insert "\n")))))))

(defun loki-ledger-place-entries (entries year)
  "在当前年度 Org 账单中按月放置 ENTRIES，并检查 YEAR 账本的余额断言。
每笔分录包含 date 和 text。有 previous 时原位更新该笔分录。
校验失败时还原这批编辑。"
  (when entries
    (save-excursion
      (save-restriction
        (widen)
        (atomic-change-group
          (dolist (entry entries)
            (loki-ledger--bill-place-entry entry year))
          (let ((journal (loki-ledger--bill-journal year))
                (default-directory (expand-file-name loki-ledger-journal-directory)))
            (dolist (entry entries)
              (unless (string-match-p (concat "^" (regexp-quote (alist-get 'text entry)) "$")
                                      journal)
                (error "%s 分录未纳入年度账本" (alist-get 'date entry))))
            (loki-ledger--bill-process journal "hledger" "-f" "-" "check" "assertions")))))
    (length entries)))

(provide 'loki-ledger-bill)

;;; loki-ledger-bill.el ends here
