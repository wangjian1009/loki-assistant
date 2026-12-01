;;; loki-assistant-daily-health.el --- 合并日记中的健康表格 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'org)
(require 'org-element)
(require 'seq)
(require 'subr-x)

(defconst loki-assistant-daily-health--fields
  '("row_key" "source_id" "stream_key" "source_record_key" "revision" "operation"
    "source_kind" "metric" "sample_kind" "original_value" "original_unit" "start_ms"
    "end_ms" "first_seen_at_ms" "utc_offset_minutes" "measurement_key" "window_key"))
(defconst loki-assistant-daily-health--segments '("row_key" "kind" "start_ms" "end_ms"))

(defun loki-assistant-daily-health--rows (table)
  "读取 TABLE 的普通行，保留每个单元格的显示内容。"
  (when table
    (org-element-map table 'table-row
      (lambda (row)
        (when (eq (org-element-property :type row) 'standard)
          (org-element-map row 'table-cell
            (lambda (cell)
              (string-trim
               (string-remove-suffix
                "|" (string-trim-right
                     (buffer-substring-no-properties (org-element-property :begin cell)
                                                     (org-element-property :end cell))))))))))))

(defun loki-assistant-daily-health--read (block failure)
  "解析 BLOCK 中的健康表和抽屉。格式错误时返回 FAILURE。"
  (when block
    (with-temp-buffer
      (insert (plist-get block :content))
      (delay-mode-hooks (org-mode))
      (let ((elements (org-element-contents (car (org-element-contents (org-element-parse-buffer)))))
            visible meta segments table-region meta-region segments-region rows records
            (counts (make-hash-table :test 'equal)))
        (dolist (element elements)
          (pcase (org-element-type element)
            ('table
             (unless visible
               (setq visible (loki-assistant-daily-health--rows element)
                     table-region (loki-assistant-daily-health--region element))))
            ('drawer
             (let* ((name (upcase (org-element-property :drawer-name element)))
                    (table (org-element-map element 'table #'identity nil t))
                    (data (loki-assistant-daily-health--rows table)))
               (pcase name
                 ("HEALTH_META"
                  (when meta-region (loki-assistant-doc--fail failure))
                  (setq meta data meta-region (loki-assistant-daily-health--region element)))
                 ("HEALTH_SEGMENTS"
                  (when segments-region (loki-assistant-doc--fail failure))
                  (setq segments data segments-region (loki-assistant-daily-health--region element))))))))
        (unless (and (or (not meta-region) (equal (car meta) loki-assistant-daily-health--fields))
                     (or (not segments-region) (equal (car segments) loki-assistant-daily-health--segments))
                     (or visible (not meta-region)))
          (loki-assistant-doc--fail failure))
        (dolist (row (cdr visible))
          (push (list (loki-assistant-daily-health--row-key row counts) row) rows))
        (setq rows (nreverse rows))
        (dolist (line (cdr meta))
          (let* ((key (seq-subseq line 1 (min (length line) 4)))
                 (revision (nth 4 line))
                 (operation (nth 5 line))
                 (row (assoc (car line) rows))
                 (parts (seq-filter (lambda (segment) (equal (car segment) (car line)))
                                    (cdr segments))))
            (unless (and (= (length line) (length loki-assistant-daily-health--fields))
                         (seq-every-p (lambda (piece) (not (string-empty-p piece))) key)
                         (not (assoc key records))
                         (string-match-p (rx string-start (+ digit) string-end) revision)
                         (or (equal operation "delete")
                             (and (equal operation "upsert")
                                  (or (not row) (not (nth 2 row))))))
              (loki-assistant-doc--fail failure))
            (when (and row (equal operation "upsert"))
              (setcdr row (list (cadr row) key)))
            (push (cons key (list line
                                  (and (equal operation "upsert") (cadr row))
                                  (and (equal operation "upsert") (mapcar #'cdr parts))))
                  records)))
        (list :header (car visible) :rows rows :records (nreverse records)
              :regions (list table-region meta-region segments-region))))))

(defun loki-assistant-daily-health--row-key (row counts)
  "计算 ROW 的摘要及它在 COUNTS 中出现的序号。"
  (let* ((digest (secure-hash 'sha256 (encode-coding-string (json-serialize (vconcat row)) 'utf-8)))
         (count (1+ (gethash digest counts 0))))
    (puthash digest count counts)
    (format "sha256:%s:%d" digest count)))

(defun loki-assistant-daily-health--region (element)
  "返回 ELEMENT 对应的正文区间，保留元素后的空行。"
  (save-excursion
    (goto-char (org-element-property :end element))
    (while (and (> (point) (org-element-property :begin element))
                (save-excursion (forward-line -1) (looking-at-p "[ \t]*$")))
      (forward-line -1))
    (cons (org-element-property :begin element) (point))))

(defun loki-assistant-daily-health--equal (a b)
  "比较记录 A 和 B 的读数、操作和业务字段。"
  (and (eq (null a) (null b))
       (equal (cdr a) (cdr b))
       (equal (nthcdr 5 (car a)) (nthcdr 5 (car b)))))

(defun loki-assistant-daily-health--table (rows)
  "渲染表格 ROWS，并在表头后插入分隔线。"
  (mapconcat (lambda (row)
               (concat "| " (string-join row " | ") " |\n"))
             rows ""))

(defun loki-assistant-daily-health--table-text (header rows)
  "生成带表头 HEADER 的可读表格。"
  (let* ((widths (mapcar #'string-width header))
         (separator (concat "|" (mapconcat (lambda (width) (make-string (+ 2 width) ?-))
                                           widths "+") "|\n")))
    (concat (loki-assistant-daily-health--table (list header))
            separator
            (if rows (loki-assistant-daily-health--table rows) ""))))

(defun loki-assistant-daily-health--merge-health-groups (current original incoming)
  "合并 CURRENT、ORIGINAL 和 INCOMING 的来源记录。"
  (let ((records (copy-tree (plist-get current :records)))
        (rows (copy-tree (plist-get current :rows))))
    (dolist (entry (plist-get incoming :records))
      (let* ((key (car entry))
             (proposed (cdr entry))
             (from (cdr (assoc key (plist-get original :records))))
             (existing (assoc key records))
             (old (cdr existing))
             (delete (equal (nth 5 (car proposed)) "delete")))
        (when (and (not delete) (not (nth 1 proposed)))
          (loki-assistant-doc--fail "invalid-request"))
        (unless (or (loki-assistant-daily-health--equal old proposed)
                    (and delete old (equal (nth 5 (car old)) "delete")))
          (unless (and (loki-assistant-daily-health--equal old from)
                       (or (not old) (nth 1 old)
                           (equal (nth 5 (car old)) "delete")))
            (loki-assistant-doc--fail "daily-block-conflict"))
          (let* ((record (copy-tree proposed))
                 (row (seq-find (lambda (row) (equal (nth 2 row) key)) rows))
                 (revision (if old (string-to-number (nth 4 (car old))) 0)))
            (setf (nth 4 (car record)) (number-to-string (1+ revision)))
            (cond (delete (setq rows (delq row rows)))
                  (row (setf (nth 1 row) (nth 1 proposed)))
                  (t (setq rows (append rows (list (list nil (nth 1 proposed) key))))))
            (if existing (setcdr existing record)
              (setq records (append records (list (cons key record)))))))))
    (cons rows records)))

(defun loki-assistant-daily-health--render (content regions header rows records)
  "将健康表格和抽屉写回 CONTENT 的 REGIONS。"
  (let ((counts (make-hash-table :test 'equal)) segments)
    (dolist (row rows)
      (let* ((key (loki-assistant-daily-health--row-key (nth 1 row) counts))
             (record (cdr (assoc (nth 2 row) records))))
        (when record
          (setcar (car record) key)
          (dolist (part (nth 2 record))
            (push (cons key part) segments)))))
    (let* ((texts (list (loki-assistant-daily-health--table-text header (mapcar #'cadr rows))
                        (concat ":HEALTH_META:\n"
                                (loki-assistant-daily-health--table-text
                                 loki-assistant-daily-health--fields
                                 (mapcar #'cadr records))
                                ":END:\n")
                        (when segments
                          (concat ":HEALTH_SEGMENTS:\n"
                                  (loki-assistant-daily-health--table-text
                                   loki-assistant-daily-health--segments (nreverse segments))
                                  ":END:\n"))))
           (edits (cl-mapcar #'cons regions texts)))
      (with-temp-buffer
        (insert content)
        (dolist (edit (sort (seq-filter #'car edits) (lambda (a b) (> (caar a) (caar b)))))
          (goto-char (caar edit))
          (delete-region (caar edit) (cdar edit))
          (when (cdr edit) (insert (cdr edit))))
        (dolist (edit edits)
          (when (and (not (car edit)) (cdr edit))
            (goto-char (point-max))
            (unless (bolp) (insert "\n"))
            (insert (cdr edit))))
        (buffer-string)))))

(defun loki-assistant-daily--merge-health (current original update)
  "按来源三元组将 UPDATE 合并到 CURRENT，核对 ORIGINAL。"
  (let* ((incoming (loki-assistant-daily-health--read update "invalid-request"))
         (old (loki-assistant-daily-health--read current "daily-block-conflict"))
         (base (loki-assistant-daily-health--read original "invalid-request"))
         (header (or (plist-get old :header) (plist-get incoming :header)))
         (block (copy-sequence (or current update))))
    (unless (and header (plist-get incoming :records)
                 (equal header (plist-get incoming :header)))
      (loki-assistant-doc--fail "invalid-request"))
    (when (and original (not current))
      (loki-assistant-doc--fail "daily-block-conflict"))
    (let* ((merged (loki-assistant-daily-health--merge-health-groups old base incoming))
           (rows (car merged))
           (records (cdr merged)))
      (unless (and current (equal rows (plist-get old :rows))
                   (equal records (plist-get old :records)))
        (unless current
          (setq block (plist-put block :tags
                                 (vconcat (delete-dups (cons "health" (append (plist-get block :tags) nil)))))))
        (setq block
              (plist-put block :content
                         (loki-assistant-daily-health--render
                          (if current (plist-get current :content) "")
                          (or (plist-get old :regions) '(nil nil nil)) header rows records))))
      block)))

(provide 'loki-assistant-daily-health)
;;; loki-assistant-daily-health.el ends here
