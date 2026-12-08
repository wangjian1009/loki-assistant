;;; loki-ledger-classify.el --- 年度账单手动分类 -*- lexical-binding: t; -*-

;;; Code:

(require 'loki-ledger-bill)
(require 'org-fold)
(require 'rx)

(declare-function consult--read "consult")

(defconst loki-ledger--classify-posting
  (rx line-start (+ blank) (? (any "*!") (+ blank))
      (group (or (seq (or "支出:" "来往:")
                      (+ (not (any " \t\n;")))
                      (* " " (+ (not (any " \t\n;")))))
                 "来往"))
      (or (>= 2 " ") "\t" (seq (* blank) (or ";" line-end)))))

(defconst loki-ledger--classify-pending
  '("支出:unknown" "支出:unkonwn" "支出:return"))

(defconst loki-ledger--classify-header
  (rx line-start (* blank)
      (regexp "[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\}")
      (? "=" (regexp "[0-9]\\{4\\}-[0-9]\\{2\\}-[0-9]\\{2\\}")) (+ blank)
      (? (any "*!") (+ blank))
      (? "(" (+ (not (any ")\n"))) ")" (+ blank))
      (group (* (not (any ";\n"))))
      (? ";" (group (* nonl))) line-end))

(defconst loki-ledger--classify-comment
  (rx line-start (+ blank) ";" (group (* nonl)) line-end))

(defvar-local loki-ledger--classify-positions nil)
(defvar-local loki-ledger--classify-accounts nil)
(defvar-local loki-ledger--classify-contexts nil)
(defvar-local loki-ledger--classify-matches nil)
(defvar-local loki-ledger--classify-tick nil)
(defvar-local loki-ledger--classify-highlight nil)
(defvar-local loki-ledger--classify-recent nil
  "本轮手动分类中最近确认的账户。")

(defvar-keymap loki-ledger--classify-minibuffer-map
  "M-n" (lambda () (interactive) (throw 'loki-ledger-classify 'next))
  "M-p" (lambda () (interactive) (throw 'loki-ledger-classify 'previous))
  "C-c C-k" #'abort-recursive-edit)

(defun loki-ledger--classify-context (posting-end block-start)
  "在 POSTING-END 取分录备注，并从 BLOCK-START 起的交易头取标题和备注。"
  (save-match-data
    (save-excursion
      (let (header title comments)
        (goto-char posting-end)
        (when (search-forward ";" (line-end-position) t)
          (push (buffer-substring-no-properties (point) (line-end-position)) comments))
        (forward-line 1)
        (while (looking-at loki-ledger--classify-comment)
          (push (match-string-no-properties 1) comments)
          (forward-line 1))
        (goto-char posting-end)
        (when (re-search-backward loki-ledger--classify-header block-start t)
          (setq header (point)
                title (string-trim (match-string-no-properties 1)))
          (when-let ((comment (match-string-no-properties 2)))
            (push comment comments))
          (forward-line 1)
          (while (looking-at loki-ledger--classify-comment)
            (push (match-string-no-properties 1) comments)
            (forward-line 1)))
        (cons header
              (delete-dups
               (append (when (and title (not (string-empty-p title)))
                         (list (cons 'title title)))
                       (cl-loop for comment in comments
                                for text = (string-trim comment)
                                unless (or (string-empty-p text)
                                           (string-suffix-p ":" text)
                                           (string-suffix-p "：" text))
                                collect (cons 'comment text)))))))))

(defun loki-ledger--classify-scan ()
  "在正文变化后，从月份账本块收集待分类分录、支出账户和来往账户。"
  (unless (eql loki-ledger--classify-tick (buffer-chars-modified-tick))
    (org-with-wide-buffer
      (let ((case-fold-search t)
            (accounts (make-hash-table :test #'equal))
            (contexts (make-hash-table :test #'eql))
            (matches (make-hash-table :test #'equal))
            positions)
        (dolist (month (append loki-ledger--bill-months nil))
          (when-let ((head (org-babel-find-named-block month)))
            (goto-char head)
            (when (looking-at-p "[ \t]*#\\+begin_src[ \t]+hledger\\_>")
              (forward-line 1)
              (let ((start (point))
                    (end (save-excursion
                           (when (re-search-forward "^[ \t]*#\\+end_src[ \t]*$" nil t)
                             (line-beginning-position)))))
                (when end
                  (let ((case-fold-search nil))
                    (while (re-search-forward loki-ledger--classify-posting end t)
                      (let* ((account (match-string-no-properties 1))
                             (position (match-beginning 1))
                             (context (loki-ledger--classify-context (match-end 1) start)))
                        (if (member account loki-ledger--classify-pending)
                            (progn
                              (push position positions)
                              (puthash position context contexts))
                          (cl-incf (gethash account accounts 0))
                          (dolist (key (cdr context))
                            (push (cons account (car context)) (gethash key matches))))))))))))
        (let* ((ranked (sort (hash-table-keys accounts)
                             (lambda (a b)
                               (let ((count-a (gethash a accounts))
                                     (count-b (gethash b accounts)))
                                 (if (= count-a count-b)
                                     (string< a b)
                                   (> count-a count-b))))))
               (recent (cl-remove-if-not (lambda (account) (gethash account accounts))
                                         loki-ledger--classify-recent)))
          (setq loki-ledger--classify-accounts
                (append recent (cl-remove-if (lambda (account) (member account recent)) ranked))))
        (setq loki-ledger--classify-positions (sort positions #'<)
              loki-ledger--classify-contexts contexts
              loki-ledger--classify-matches matches
              loki-ledger--classify-tick (buffer-chars-modified-tick))))))

(defun loki-ledger--classify-candidates (position)
  "将与 POSITION 共享标题或备注的历史分类提到候选列表前面。"
  (let* ((context (gethash position loki-ledger--classify-contexts))
         (header (car context))
         (matched (make-hash-table :test #'equal))
         preferred other)
    (dolist (key (cdr context))
      (dolist (entry (gethash key loki-ledger--classify-matches))
        (unless (eql (cdr entry) header)
          (puthash (car entry) t matched))))
    (dolist (account loki-ledger--classify-accounts)
      (if (gethash account matched)
          (push account preferred)
        (push account other)))
    (nconc (nreverse preferred) (nreverse other))))

(defun loki-ledger--classify-visible-positions ()
  "返回当前可编辑范围内的待分类分录。"
  (loki-ledger--classify-scan)
  (cl-remove-if-not (lambda (position) (<= (point-min) position (point-max)))
                    loki-ledger--classify-positions))

(defun loki-ledger--classify-show (position)
  "显示并标记 POSITION 对应的分录。"
  (goto-char position)
  (when (org-invisible-p)
    (org-fold-show-context 'isearch))
  (unless (overlayp loki-ledger--classify-highlight)
    (setq loki-ledger--classify-highlight (make-overlay (point) (point)))
    (overlay-put loki-ledger--classify-highlight 'face 'highlight))
  (save-excursion
    (beginning-of-line)
    (when (looking-at loki-ledger--classify-posting)
      (move-overlay loki-ledger--classify-highlight (match-beginning 1) (match-end 1)))))

(defun loki-ledger--classify-apply (position account)
  "在 POSITION 的分录写入 ACCOUNT，保留金额位置和备注。"
  (goto-char position)
  (beginning-of-line)
  (unless (and (looking-at loki-ledger--classify-posting)
               (member (match-string-no-properties 1) loki-ledger--classify-pending))
    (user-error "当前分录已变化，请重新启动分类"))
  (let* ((start (match-beginning 1))
         (finish (match-end 1))
         (old-width (string-width (match-string-no-properties 1))))
    (goto-char finish)
    (skip-chars-forward " ")
    (let ((padding (- (point) finish)))
      (undo-boundary)
      (atomic-change-group
        (delete-region start (if (>= padding 2) (point) finish))
        (goto-char start)
        (insert account)
        (when (>= padding 2)
          (insert (make-string (max 2 (+ padding old-width (- (string-width account)))) ?\s))))
      (undo-boundary)))
  (setq loki-ledger--classify-recent
        (cons account (delete account loki-ledger--classify-recent))))

(define-minor-mode loki-ledger-classify-mode
  "显示年度账单的支出分类状态。"
  :group 'loki-ledger
  :lighter " 分类"
  (unless loki-ledger-classify-mode
    (when (overlayp loki-ledger--classify-highlight)
      (delete-overlay loki-ledger--classify-highlight))
    (setq loki-ledger--classify-highlight nil
          loki-ledger--classify-tick nil
          loki-ledger--classify-positions nil
          loki-ledger--classify-contexts nil
          loki-ledger--classify-matches nil
          loki-ledger--classify-accounts nil)))

;;;###autoload
(defun loki-ledger-classify-start ()
  "重新收集当前年度账单的待分类分录并启动手动分类。"
  (interactive)
  (unless (loki-ledger--bill-year)
    (user-error "请在年度 Org 账单缓冲区启动分类"))
  (barf-if-buffer-read-only)
  (setq loki-ledger--classify-tick nil
        loki-ledger--classify-recent nil)
  (let* ((positions (loki-ledger--classify-visible-positions))
         (position (or (cl-find-if (lambda (pos) (>= pos (line-beginning-position))) positions)
                       (car positions))))
    (unless position (user-error "当前范围内没有待分类分录"))
    (unless loki-ledger--classify-accounts
      (user-error "账单中没有可选的支出或来往账户"))
    (unless (require 'consult nil t)
      (user-error "支出分类需要 Consult"))
    (loki-ledger-classify-mode 1)
    (unwind-protect
        (condition-case nil
            (progn
              (while position
                (loki-ledger--classify-show position)
                (let* ((tick (buffer-chars-modified-tick))
                       (choice
                        (catch 'loki-ledger-classify
                          (consult--read
                           (loki-ledger--classify-candidates position)
                           :prompt (format "支出分类（剩 %d 条，M-n/M-p 切换分录）: "
                                           (length positions))
                           :keymap loki-ledger--classify-minibuffer-map
                           :sort nil :require-match t :preview-key nil))))
                  (unless (= tick (buffer-chars-modified-tick))
                    (user-error "选择期间账单已修改，请重新启动分类"))
                  (pcase choice
                    ('next (setq position (or (cadr (memq position positions)) position)))
                    ('previous
                     (setq position (or (cadr (memq position (reverse positions))) position)))
                    (account
                     (loki-ledger--classify-apply position account)
                     (setq positions (loki-ledger--classify-visible-positions)
                           position (or (cl-find-if (lambda (pos) (> pos (line-end-position)))
                                                    positions)
                                        (car positions)))))))
              (message "待分类分录已处理完毕"))
          (quit (message "已退出支出分类")))
      (loki-ledger-classify-mode -1))))

(provide 'loki-ledger-classify)

;;; loki-ledger-classify.el ends here
