;;; loki-assistant-daily-blocks.el --- 日记块的内部写入机制 -*- lexical-binding: t; -*-

(require 'org)
(require 'org-element)
(require 'subr-x)
(require 'loki-assistant-daily)

(defvar org-roam-dailies-capture-templates)
(declare-function org-roam-db-update-file "org-roam-db" (&optional file-path))

(defun loki-assistant-daily--file (root date)
  "返回 ROOT 内 DATE 对应的唯一日记文件。"
  (when (file-directory-p root)
    (let ((files (directory-files-recursively
                  root (rx string-start (literal date) ".org" string-end))))
      (when (cdr files)
        (user-error "同一日期存在多份日记"))
      (when-let* ((file (car files)))
        (unless (and (file-regular-p file)
                     (equal (file-truename file)
                            (expand-file-name (file-relative-name file root)
                                              (file-truename root))))
          (user-error "日记路径无效"))
        file))))

(defun loki-assistant-daily--block (tag title)
  "返回有直属 TAG 且匹配可选 TITLE 的唯一标题。"
  (let* ((headings
          (org-element-map (org-element-parse-buffer 'headline) 'headline
            (lambda (headline)
              (when (and (or (null title) (equal title (org-element-property :raw-value headline)))
                         (member tag (org-element-property :tags headline)))
                headline)))))
    (when (cdr headings)
      (signal 'loki-assistant-daily-conflict '("同一天有多个匹配的日记块")))
    (car headings)))

(defun loki-assistant-daily--body-start (heading)
  "返回 HEADING 的标题行之后的位置。"
  (save-excursion
    (goto-char (org-element-property :begin heading))
    (line-beginning-position 2)))

(defun loki-assistant-daily--replace-block (date tag title update)
  "更新 DATE 中 TITLE 和直属 TAG 对应的正文。
标题前留空行，正文紧接标题。当天新建的块记录创建时间。"
  (let* ((heading (loki-assistant-daily--block tag title))
         (heading-start (when heading (org-element-property :begin heading)))
         (start (when heading (loki-assistant-daily--body-start heading)))
         (end (when heading (org-element-property :end heading)))
         (body (when heading (buffer-substring-no-properties start end)))
         replacement)
    (unless (or heading title)
      (user-error "找不到要更新的日记块"))
    (setq replacement (funcall update body))
    (unless (stringp replacement)
      (user-error "日记块更新须返回 Org 正文"))
    (setq replacement (string-trim-left replacement (rx (+ (seq (* (any " \t")) "\n")))))
    (unless (or (equal replacement body)
                (and (null heading) (string-empty-p replacement)))
      (unless (or (string-empty-p replacement) (string-suffix-p "\n" replacement))
        (setq replacement (concat replacement "\n")))
      (let ((level (if heading (org-element-property :level heading) 1)))
        (with-temp-buffer
          (insert replacement)
          (delay-mode-hooks (org-mode))
          (when (org-element-map (org-element-parse-buffer) 'headline
                  (lambda (child) (<= (org-element-property :level child) level)) nil t)
            (user-error "日记块正文包含块外标题"))))
      (if heading
          (progn
            (delete-region start end)
            (goto-char start))
        (goto-char (point-max))
        (unless (bolp) (insert "\n"))
        (setq heading-start (point))
        (insert "* " title "\n")
        (goto-char heading-start)
        (org-set-tags (list tag))
        (forward-line 1))
      (unless (bolp) (insert "\n"))
      (let ((body-start (point)))
        (insert replacement)
        (unless heading
          (let ((now (current-time)))
            (when (equal date (format-time-string "%F" now))
              (goto-char heading-start)
              (org-end-of-meta-data)
              (insert (format-time-string (org-time-stamp-format t t) now) "\n")
              (setq replacement (buffer-substring-no-properties body-start (point-max))))))))
    (when heading-start
      (save-excursion
        (goto-char heading-start)
        (unless (and (not (bobp))
                     (save-excursion
                       (forward-line -1)
                       (looking-at-p (rx (* (any " \t")) eol))))
          (insert "\n"))))
    replacement))

(defun loki-assistant-daily--validate-date (date)
  "确认 DATE 为有效的自然日。"
  (unless (and (stringp date)
               (string-match-p (rx string-start (= 4 digit) "-" (= 2 digit) "-" (= 2 digit)
                                   string-end)
                               date)
               (equal date (ignore-errors
                             (format-time-string "%F" (date-to-time (concat date "T00:00:00Z")) t))))
    (user-error "日记日期须为有效的 YYYY-MM-DD")))

(defun loki-assistant-daily-read-block (date tag &optional title)
  "按 DATE、直属 TAG 和可选 TITLE 读取已保存的完整 Org 正文。
正文包含子标题。找不到日记或块时返回 nil。多处匹配时报告错误。"
  (loki-assistant-daily--validate-date date)
  (when-let* ((file (loki-assistant-daily--file (loki-assistant-daily-directory) date)))
    (loki-assistant-daily-read-file
     file (lambda () (loki-assistant-daily--read-body tag title)))))

(defun loki-assistant-daily--read-body (tag title)
  "读取当前日记中匹配 TAG 与 TITLE 的完整正文。"
  (when-let* ((heading (loki-assistant-daily--block tag title)))
    (buffer-substring-no-properties (loki-assistant-daily--body-start heading)
                                     (org-element-property :end heading))))

(defun loki-assistant-daily-read-blocks (tag title visit)
  "向 VISIT 逐个提供匹配 TAG 和 TITLE 的日记日期与完整正文。"
  (let ((dates (make-hash-table :test #'equal))
        (root (loki-assistant-daily-directory)))
    (dolist (file (loki-assistant-daily-files))
      (when (and (not (file-remote-p file)) (file-in-directory-p file root)
                 (string-match-p (rx string-start (= 4 digit) "-" (= 2 digit) "-" (= 2 digit)
                                     ".org" string-end)
                                 (file-name-nondirectory file)))
        (let ((date (file-name-base file)))
          (when (gethash date dates)
            (signal 'loki-assistant-daily-conflict '("同一日期存在多份日记")))
          (puthash date t dates)
          (when-let* ((body (loki-assistant-daily-read-file
                             file (lambda () (loki-assistant-daily--read-body tag title)))))
            (funcall visit date body)))))))

(defun loki-assistant-daily-update-block (date tag title update)
  "在 DATE 上原子更新 TITLE 和直属 TAG 对应的完整 Org 正文。
调用 UPDATE 时传入原文或 nil，其返回值为替换后的完整正文。
TITLE 为 nil 时仅按标签定位已有块。创建时须指定标题，当天的新块记录创建时间。
缺少日记时使用模板。保存后返回正文。"
  (unless (and (or (null title)
                   (and (stringp title) (not (string-blank-p title))
                        (equal title (string-trim title))
                        (not (string-match-p
                              (rx (or cntrl (seq blank ":" (+ (any alnum "_@#%:")) ":" string-end)))
                              title))))
               (stringp tag)
               (string-match-p (rx string-start (+ (any alnum "_@#%")) string-end) tag))
    (user-error "日记块标题或标签无效"))
  (loki-assistant-daily--validate-date date)
  (let* ((file (loki-assistant-daily--file (loki-assistant-daily-directory) date))
         (apply-edit (lambda () (loki-assistant-daily--replace-block date tag title update)))
         result)
    (if file
        (setq result (loki-assistant-daily-edit-file file apply-edit))
      (unless title (user-error "找不到要更新的日记块"))
      (setq file
            (loki-assistant-daily-capture
             (caar org-roam-dailies-capture-templates)
             (lambda ()
               (org-with-wide-buffer
                (delete-region (line-beginning-position) (line-beginning-position 2))
                (setq result (funcall apply-edit))))
             (lambda (reason)
               (pcase reason
                 ('template (user-error "日记模板不可用"))
                 ('conflict (signal 'loki-assistant-daily-conflict nil))
                 (_ (user-error "保存日记失败"))))
             (org-read-date nil t (concat date " 12:00")) (concat date ".org"))))
    (ignore-errors (org-roam-db-update-file file))
    result))

(provide 'loki-assistant-daily-blocks)
;;; loki-assistant-daily-blocks.el ends here
