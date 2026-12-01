;;; loki-assistant-daily-blocks.el --- 读写日记标题块 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'org)
(require 'org-element)
(require 'loki-assistant-daily)
(require 'loki-assistant-doc)

(defvar org-roam-directory)
(defvar org-roam-dailies-directory)
(defvar org-roam-dailies-capture-templates)
(defvar org-roam-db-update-on-save)
(declare-function org-roam-db-update-file "org-roam-db" (&optional file-path))
(autoload 'loki-assistant-daily--merge-health "loki-assistant-daily-health")

(defun loki-assistant-daily--root ()
  "返回 Org-roam 日记的本地目录。"
  (let ((root (expand-file-name org-roam-dailies-directory org-roam-directory)))
    (when (file-remote-p root)
      (loki-assistant-doc--fail "doc-unavailable"))
    root))

(defun loki-assistant-daily-directory ()
  "向文档服务返回 Org-roam 日记目录。"
  (catch 'loki-assistant-doc-error
    (list (list 'result (cons 'directory (loki-assistant-daily--root))))))

(defun loki-assistant-daily--file (root date)
  "读取 ROOT 中唯一对应 DATE 的日记路径。"
  (when (file-directory-p root)
    (let ((files (directory-files-recursively
                  root (rx string-start (literal date) ".org" string-end))))
      (when (cdr files)
        (loki-assistant-doc--fail "daily-block-conflict"))
      (when-let* ((file (car files)))
        (unless (and (file-regular-p file)
                     (equal (file-truename file)
                            (expand-file-name (file-relative-name file root)
                                              (file-truename root))))
          (loki-assistant-doc--fail "daily-block-conflict"))
        file))))

(defun loki-assistant-daily--properties (pairs)
  "将直属属性 PAIRS 转成键顺序稳定的 JSON 对象。"
  (let ((properties (make-hash-table :test 'equal)))
    (dolist (pair (sort pairs (lambda (a b) (string< (car a) (car b)))))
      (puthash (car pair) (cdr pair) properties))
    properties))

(defun loki-assistant-daily--equal (a b)
  "比较日记块 A 和 B 的内容。"
  (equal (json-serialize a) (json-serialize b)))

(defun loki-assistant-daily--headings ()
  "返回各标题的起点、块、正文起点和正文终点。"
  (org-element-map (org-element-parse-buffer) 'headline
    (lambda (headline)
      (let* ((begin (org-element-property :begin headline))
             (section (car (org-element-contents headline)))
             (body (save-excursion (goto-char begin) (line-beginning-position 2)))
             (end (if (eq (org-element-type section) 'section)
                      (org-element-property :end section) body))
             (drawer (and (eq (org-element-type section) 'section)
                          (org-element-map section 'property-drawer #'identity nil t)))
             (text (if drawer
                       (concat (buffer-substring-no-properties
                                body (org-element-property :begin drawer))
                               (buffer-substring-no-properties
                                (org-element-property :end drawer) end))
                     (buffer-substring-no-properties body end)))
             (pairs (when drawer
                      (org-element-map drawer 'node-property
                        (lambda (property)
                          (cons (upcase (org-element-property :key property))
                                (org-element-property :value property)))))))
        (list begin
              (list :title (save-excursion
                             (goto-char begin)
                             (looking-at org-heading-regexp)
                             (string-trim-right
                              (replace-regexp-in-string
                               "[ \t]+:[[:alnum:]_@#%:]+:\\'" ""
                               (string-trim (match-string-no-properties 2)))))
                    :tags (vconcat (org-element-property :tags headline))
                    :properties (loki-assistant-daily--properties pairs)
                    :content text)
              body end)))))

(defun loki-assistant-daily--insert-body (block)
  "在当前位置插入 BLOCK 的直属属性与正文。"
  (let ((properties (plist-get block :properties)))
    (unless (zerop (hash-table-count properties))
      (insert ":PROPERTIES:\n")
      (maphash (lambda (key value) (insert ":" key ": " value "\n")) properties)
      (insert ":END:\n")))
  (insert (plist-get block :content)))

(defun loki-assistant-daily--insert (block)
  "在当前位置插入一级标题 BLOCK。"
  (insert "* " (plist-get block :title))
  (when (> (length (plist-get block :tags)) 0)
    (insert " :" (mapconcat #'identity (plist-get block :tags) ":") ":"))
  (insert "\n")
  (loki-assistant-daily--insert-body block))

(defun loki-assistant-daily--input (block)
  "校验并规范化提交的 BLOCK。"
  (let ((title (plist-get block :title))
        (tags (plist-get block :tags))
        (properties (plist-get block :properties))
        (content (plist-get block :content))
        pairs)
    (unless (and (stringp title) (not (string-blank-p title))
                 (equal title (string-trim title))
                 (not (string-match-p "[[:cntrl:]]\\|\\(?:^\\|[ \t]\\):[[:alnum:]_@#%:]+:\\'" title))
                 (vectorp tags)
                 (seq-every-p (lambda (tag)
                                (and (stringp tag)
                                     (string-match-p (rx string-start (+ (any alnum "_@#%")) string-end) tag)))
                              tags)
                 (or (null properties) (proper-list-p properties))
                 (stringp content) (not (string-match-p "[\000\r]" content)))
      (loki-assistant-doc--fail "invalid-request"))
    (while properties
      (let* ((name (pop properties))
             (key (and (keywordp name) (upcase (substring (symbol-name name) 1))))
             (value (pop properties)))
        (unless (and key (string-match-p (rx string-start (+ (any "A-Z0-9_@#%.-")) string-end) key)
                     (not (assoc key pairs))
                     (stringp value) (not (string-match-p "[[:cntrl:]]" value)))
          (loki-assistant-doc--fail "invalid-request"))
        (push (cons key (string-trim value)) pairs)))
    (let ((block (list :title title :tags tags
                       :properties (loki-assistant-daily--properties pairs)
                       :content (if (or (string-empty-p content) (string-suffix-p "\n" content))
                                    content (concat content "\n")))))
      (with-temp-buffer
        (delay-mode-hooks (org-mode))
        (loki-assistant-daily--insert block)
        (let* ((headings (loki-assistant-daily--headings))
               (parsed (cadar headings)))
          (unless (and (= (length headings) 1)
                       (equal title (plist-get parsed :title))
                       (loki-assistant-daily--equal block parsed))
            (loki-assistant-doc--fail "invalid-request"))))
      block)))

(defun loki-assistant-daily--target (block)
  "从 BLOCK 得到健康类型或普通标题。"
  (if-let* ((type (gethash "HEALTH_RECORD_TYPE" (plist-get block :properties))))
      (progn
        (unless (member type '("metric" "medication" "exercise"))
          (loki-assistant-doc--fail "invalid-request"))
        (cons 'health type))
    (cons 'title (plist-get block :title))))

(defun loki-assistant-daily--matches (target block)
  "检查现有 BLOCK 是否对应 TARGET。"
  (let ((type (gethash "HEALTH_RECORD_TYPE" (plist-get block :properties))))
    (pcase (car target)
      ('health (equal (cdr target) type))
      ('title (and (not type) (equal (cdr target) (plist-get block :title)))))))

(defun loki-assistant-daily--inputs (blocks)
  "返回 BLOCKS 中每个待更新目标及规范化后的块。"
  (unless (vectorp blocks)
    (loki-assistant-doc--fail "invalid-request"))
  (let (entries)
    (seq-doseq (input blocks)
      (let* ((block (loki-assistant-daily--input input))
             (target (loki-assistant-daily--target block)))
        (when (assoc target entries)
          (loki-assistant-doc--fail "invalid-request"))
        (push (cons target block) entries)))
    (nreverse entries)))

(defun loki-assistant-daily--apply (updates previous)
  "核对并应用 UPDATES 和 PREVIOUS，按提交顺序返回保存后的块。"
  (let ((headings (loki-assistant-daily--headings)) edits results)
    (dolist (entry updates)
      (let* ((target (car entry))
             (block (cdr entry))
             (matches (seq-filter (lambda (heading)
                                    (loki-assistant-daily--matches target (cadr heading)))
                                  headings))
             (heading (car matches))
             (current (cadr heading))
             (original (cdr (assoc target previous)))
             (merged
              (cond
               ((cdr matches) (loki-assistant-doc--fail "daily-block-conflict"))
               ((eq (car target) 'health)
                (loki-assistant-daily--merge-health current original block))
               ((or (loki-assistant-daily--equal current block)
                    (loki-assistant-daily--equal current original)) block)
               (t (loki-assistant-doc--fail "daily-block-conflict")))))
        (unless (loki-assistant-daily--equal current merged)
          (push (cons heading merged) edits))
        (push merged results)))
    ;; 从文件末尾向前替换，避免较早的修改移动尚待更新的标题。
    (dolist (edit (sort (seq-filter #'car edits)
                        (lambda (a b) (> (caar a) (caar b)))))
      (cl-destructuring-bind (begin current body end) (car edit)
        (let ((block (cdr edit)))
          (delete-region body end)
          (goto-char body)
          (loki-assistant-daily--insert-body block)
          (unless (equal (plist-get current :tags) (plist-get block :tags))
            (goto-char begin)
            (org-set-tags (append (plist-get block :tags) nil))))))
    (dolist (edit (nreverse edits))
      (unless (car edit)
        (goto-char (point-max))
        (unless (bolp) (insert "\n"))
        (loki-assistant-daily--insert (cdr edit))))
    (vconcat (nreverse results))))

(defun loki-assistant-daily--patch-existing (file updates previous)
  "在 FILE 内校验并保存 UPDATES，返回更新结果。"
  (let* ((visiting (org-find-base-buffer-visiting file))
         (enable-local-variables nil)
         (enable-local-eval nil)
         (org-roam-db-update-on-save nil)
         (conflict (lambda (&rest _) (loki-assistant-doc--fail "daily-block-conflict")))
         (buffer (or visiting (find-file-noselect file))))
    (unwind-protect
        (with-current-buffer buffer
          (loki-assistant-daily-check-buffer buffer conflict)
          (org-with-wide-buffer
           (cl-letf (((symbol-function 'ask-user-about-lock) conflict)
                     ((symbol-function 'ask-user-about-supersession-threat) conflict))
             (atomic-change-group
               (let ((result (loki-assistant-daily--apply updates previous)))
                 (when (buffer-modified-p)
                   (unless (verify-visited-file-modtime buffer) (funcall conflict))
                   (save-buffer))
                 result)))))
      (unless visiting
        (with-current-buffer buffer
          (set-buffer-modified-p nil))
        (kill-buffer buffer)))))

(defun loki-assistant-daily--patch-new (date updates previous)
  "用日记模板创建 DATE 的文件并写入 UPDATES。"
  (when previous (loki-assistant-doc--fail "daily-block-conflict"))
  (let* ((time (org-read-date nil t (concat date " 12:00")))
         (key (caar org-roam-dailies-capture-templates))
         result)
    (cons
     (loki-assistant-daily-capture
      key
      (lambda ()
        (org-with-wide-buffer
         (delete-region (line-beginning-position) (line-beginning-position 2))
         (setq result (loki-assistant-daily--apply updates nil))))
      (lambda (reason)
        (loki-assistant-doc--fail
         (pcase reason
           ('template "daily-template-unavailable")
           ('conflict "daily-block-conflict")
           (_ "daily-save-failed"))))
      time (concat date ".org"))
     result)))

(defun loki-assistant-daily-patch (request)
  "处理日记块更新 REQUEST，保存成功后返回相应的块。"
  (catch 'loki-assistant-doc-error
    (condition-case nil
        (let* ((date (plist-get request :date))
               (updates (loki-assistant-daily--inputs (plist-get request :blocks)))
               (previous (when (plist-get request :previous_blocks)
                           (loki-assistant-daily--inputs (plist-get request :previous_blocks)))))
          (unless (and (stringp date) (loki-assistant-doc--date date) updates
                       (seq-every-p (lambda (entry) (assoc (car entry) updates)) previous))
            (loki-assistant-doc--fail "invalid-request"))
          (let* ((root (loki-assistant-daily--root))
                 (existing (loki-assistant-daily--file root date))
                 (saved (if existing
                            (cons existing
                                  (loki-assistant-daily--patch-existing existing updates previous))
                          (loki-assistant-daily--patch-new date updates previous))))
            (ignore-errors (org-roam-db-update-file (car saved)))
            (list (list 'result (cons 'blocks (cdr saved))))))
      (error (loki-assistant-doc--fail "daily-save-failed")))))

(provide 'loki-assistant-daily-blocks)
;;; loki-assistant-daily-blocks.el ends here
