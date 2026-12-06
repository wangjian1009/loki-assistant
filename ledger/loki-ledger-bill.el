;;; loki-ledger-bill.el --- 年度 Org 账单通用操作 -*- lexical-binding: t; -*-

;;; Code:

(require 'loki-ledger)
(require 'ob-tangle)
(require 'rx)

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

(defconst loki-ledger--bill-posting-amount
  (rx string-start (+ blank)
      (+ (not (any " \t\n;"))) (* " " (+ (not (any " \t\n;"))))
      (group (>= 2 blank))
      (group (optional (any "+-")) (+ (any "0-9,")) (optional "." (+ digit)))
      (or blank string-end)))

(defconst loki-ledger--bill-posting-cost
  (rx string-start
      (* (or (not (any "\n\"@;{}"))
             (seq "\"" (* (or (not (any "\"\\\n")) (seq "\\" nonl))) "\"")
             (seq "{" (* (or (not (any "}\";\n"))
                             (seq "\"" (* (or (not (any "\"\\\n")) (seq "\\" nonl))) "\""))) "}")))
      (or "@@" "@") (group (+ blank))
      (optional (any "+-")) (+ (any "0-9,")) (optional "." (+ digit))
      (+ blank) (any "¥$€£")))

(defun loki-ledger--bill-align-entry (text)
  "对齐 TEXT 中的金额和份额，并让各笔基金成本的货币符号对齐。"
  (save-match-data
    (let* ((lines (split-string text "\n"))
           (amount-column 50)
           (rows
            (mapcar
             (lambda (line)
               (when (string-match loki-ledger--bill-posting-amount line)
                 (let ((account (substring line 0 (match-beginning 1)))
                       (amount (match-string 2 line))
                       (rest (substring line (match-end 2))))
                   (setq amount-column (max amount-column (+ (string-width account)
                                                             2 (string-width amount))))
                   (list account amount rest))))
             lines))
           (cost-column 0)
           (aligned
            (cl-mapcar
             (lambda (line row)
               (if (null row)
                   (list line)
                 (cl-destructuring-bind (account amount suffix) row
                   (let ((prefix (concat account
                                         (make-string (- amount-column (string-width account)
                                                         (string-width amount)) ?\s)
                                         amount)))
                     (if (string-match loki-ledger--bill-posting-cost suffix)
                         (let* ((before (concat prefix (substring suffix 0 (match-beginning 1))))
                                (cost (substring suffix (match-end 1) (match-end 0)))
                                (after (substring suffix (match-end 0))))
                           (setq cost-column (max cost-column (+ (string-width before)
                                                                 1 (string-width cost))))
                           (list before cost after))
                       (list (concat prefix suffix)))))))
             lines rows)))
      (mapconcat (lambda (line)
                   (cl-destructuring-bind (before &optional cost after) line
                     (if cost
                         (concat before (make-string (- cost-column (string-width before)
                                                         (string-width cost)) ?\s)
                                 cost after)
                       before)))
                 aligned "\n"))))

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
      (let* ((end (save-excursion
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
          (insert text "\n"))))))

(defun loki-ledger-place-entries (entries year)
  "在当前年度 Org 账单中按月放置 ENTRIES，并检查 YEAR 账本的余额断言。
每笔分录包含 date 和 text。有 previous 时原位更新该笔分录。
写入前对齐金额。校验失败时还原这批编辑。"
  (when entries
    (let ((formatted
           (mapcar (lambda (entry)
                     (let ((copy (copy-alist entry)))
                       (setf (alist-get 'text copy) (loki-ledger--bill-align-entry (alist-get 'text entry)))
                       copy))
                   entries)))
      (save-excursion
        (save-restriction
          (widen)
          (atomic-change-group
            (dolist (entry formatted)
              (loki-ledger--bill-place-entry entry year))
            (let ((journal (loki-ledger--bill-journal year))
                  (default-directory (expand-file-name loki-ledger-journal-directory)))
              (dolist (entry formatted)
                (unless (string-match-p (concat "^" (regexp-quote (alist-get 'text entry)) "$")
                                        journal)
                  (error "%s 分录未纳入年度账本" (alist-get 'date entry))))
              (loki-ledger--bill-process journal "hledger" "-f" "-" "check" "assertions"))))))
    (length entries)))

(provide 'loki-ledger-bill)

;;; loki-ledger-bill.el ends here
