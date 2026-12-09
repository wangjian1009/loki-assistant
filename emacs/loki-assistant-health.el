;;; loki-assistant-health.el --- 读写日记中的健康测量 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'org-table)
(require 'seq)
(require 'subr-x)
(require 'loki-assistant-daily)

(defconst loki-assistant-health--table "health_measurements")
(defconst loki-assistant-health--header '("指标" "采集时间" "读数" "来源"))
(defconst loki-assistant-health--metrics '(("blood_glucose" "血糖" "mmol/L")
                                         ("uric_acid" "尿酸" "µmol/L")
                                         ("body_weight" "体重" "kg")
                                         ("steps" "步数" "步")
                                         ("active_energy" "活动热量" "kcal")))
(defconst loki-assistant-health--huawei-activity-script
  (expand-file-name "../scripts/huawei-health-activity.py"
                    (file-name-directory (or load-file-name buffer-file-name))))
(defconst loki-assistant-health--value
  (rx string-start (+ digit) (optional "." (+ digit)) string-end))
(defconst loki-assistant-health--time
  (rx string-start (or (seq (any "01") digit) (seq "2" (any "0-3")))
      ":" (any "0-5") digit ":" (any "0-5") digit string-end))

(defun loki-assistant-health--valid-origin (metric time type id)
  "校验 METRIC 的采集时间 TIME、来源类型 TYPE 和标识 ID。"
  (if (member metric '("steps" "active_energy"))
      (and (equal time "") (equal type "huawei_health") (equal id ""))
    (and (stringp time)
         (string-match-p loki-assistant-health--time time)
         (stringp type)
         (string-match-p (rx string-start (+ (any "a-z0-9_")) string-end) type)
         (stringp id)
         (string-match-p (rx string-start (+ (any "a-zA-Z0-9_-")) string-end) id))))

(defun loki-assistant-health--row (measurement)
  "将 MEASUREMENT 转成日记表格行。"
  (let* ((metric (plist-get measurement :metric))
         (time (plist-get measurement :time))
         (value (plist-get measurement :value))
         (type (plist-get measurement :device-type))
         (id (plist-get measurement :device-id))
         (name (or (plist-get measurement :device-name)
                   (if (equal id "") "运动健康" id)))
         (definition (assoc metric loki-assistant-health--metrics)))
    (unless (and definition
                 (loki-assistant-health--valid-origin metric time type id)
                 (stringp value)
                 (string-match-p loki-assistant-health--value value)
                 (stringp name) (not (string-blank-p name))
                 (not (string-match-p (rx (or (any "[]|") cntrl)) name)))
      (user-error "健康测量字段无效"))
    (list (nth 1 definition) time (concat value " " (nth 2 definition))
          (format "[[health:%s][%s]]"
                  (if (string-empty-p id) type (concat type "/" id))
                  name))))

(defun loki-assistant-health--key (row)
  "从 ROW 提取指标、采集时间和设备链接。"
  (let ((source (nth 3 row)))
    (when (and (= (length row) 4) source
               (string-match (rx string-start "[[health:" (group (+ (not (any "]")))) "]")
                             source))
      (list (car row) (cadr row) (match-string 1 source)))))

(defun loki-assistant-health--insert-row (row)
  "在当前位置写入表格 ROW。"
  (insert "| " (string-join row " | ") " |\n"))

(defun loki-assistant-health--table-element ()
  "返回当前健康块直属正文中的测量表。"
  (let ((tables
         (org-element-map (org-element-parse-buffer) 'table
           (lambda (table)
             (when (and (eq (org-element-type (org-element-property :parent table)) 'section)
                        (equal (org-element-property :name table)
                               loki-assistant-health--table))
               table)))))
    (when (cdr tables)
      (user-error "同一健康块中存在多个 health_measurements 表"))
    (car tables)))

(defun loki-assistant-health--table-rows ()
  "读取当前位置的测量表数据行。"
  (let ((rows (org-table-to-lisp)))
    (unless (equal (car rows) loki-assistant-health--header)
      (user-error "health_measurements 的表头无效"))
    (cdr rows)))

(defmacro loki-assistant-health--with-content (content &rest body)
  "在临时 Org 缓冲区中以 CONTENT 的直属正文为范围执行 BODY。"
  (declare (indent 1))
  `(with-temp-buffer
     (insert (or ,content ""))
     (delay-mode-hooks (org-mode))
     (let* ((element (car (org-element-contents (org-element-parse-buffer))))
            (end (if (eq (org-element-type element) 'section)
                     (org-element-property :end element)
                   (point-min))))
       (save-restriction
         (narrow-to-region (point-min) end)
         (goto-char (point-min))
         ,@body))))

(defun loki-assistant-health--measurement (row)
  "将有已知指标和设备链接的 ROW 转回测量数据。"
  (when-let* (((consp row))
              (key (loki-assistant-health--key row))
              (definition (seq-find (lambda (metric) (equal (cadr metric) (car row)))
                                    loki-assistant-health--metrics))
              (suffix (concat " " (nth 2 definition)))
              ((string-suffix-p suffix (nth 2 row)))
              (value (string-remove-suffix suffix (nth 2 row)))
              ((string-match-p loki-assistant-health--value value))
              ((string-match (rx string-start "[[health:"
                                 (group (+ (any "a-z0-9_")))
                                 (optional "/" (group (+ (any "a-zA-Z0-9_-")))) "]["
                                 (group (+ (not (any "]")))) "]]" string-end)
                             (nth 3 row))))
    (let* ((source (nth 3 row))
           (metric (car definition))
           (time (cadr row))
           (type (match-string 1 source))
           (id (or (match-string 2 source) ""))
           (name (match-string 3 source)))
      (when (loki-assistant-health--valid-origin metric time type id)
        (list :metric metric :time time :value value
              :device-type type :device-id id :device-name name)))))

(defun loki-assistant-health-read (date)
  "返回 DATE 日记中的设备测量，使用与写入一致的 plist 字段。"
  (loki-assistant-health--read-content
   (loki-assistant-daily-read-block date "health" "健康")))

(defun loki-assistant-health--read-content (content)
  "解析 CONTENT 中的测量表。"
  (loki-assistant-health--with-content content
    (when-let* ((table (loki-assistant-health--table-element)))
      (goto-char (org-element-property :post-affiliated table))
      (delq nil (mapcar #'loki-assistant-health--measurement
                        (loki-assistant-health--table-rows))))))

(defun loki-assistant-health--merge (rows bases)
  "将 ROWS 合并到当前健康块，返回实际写入的行数。"
  (let* ((table (loki-assistant-health--table-element))
         (existing (make-hash-table :test 'equal))
         updates additions start end)
    (when table
      (goto-char (org-element-property :post-affiliated table))
      (setq start (point) end (copy-marker (org-table-end) t))
      (let ((contents (loki-assistant-health--table-rows)))
        (forward-line 1)
        (dolist (cells contents)
          (when-let* (((consp cells))
                      (key (loki-assistant-health--key cells)))
            (push (cons (point) cells) (gethash key existing)))
          (forward-line 1))))
    (dolist (row rows)
      (let* ((key (loki-assistant-health--key row))
             (matches (gethash key existing))
             (base (gethash key bases 'unconditional)))
        (when (cdr matches)
          (signal 'loki-assistant-daily-conflict '("健康表中存在多条相同时间和来源的测量")))
        (when (and (not (eq base 'unconditional))
                   (not (equal (nth 2 row) (nth 2 (cdar matches))))
                   (not (equal base (nth 2 (cdar matches)))))
          (signal 'loki-assistant-daily-conflict '("健康测量在电脑上已更改")))
        (cond
         ((null matches) (push row additions))
         ((not (equal (nth 2 row) (nth 2 (cdar matches))))
          (push (cons (caar matches) (append (seq-take row 3) (nthcdr 3 (cdar matches))))
                updates)))))
    (when (or additions updates)
      (if table
          (dolist (update (sort updates (lambda (a b) (> (car a) (car b)))))
            (goto-char (car update))
            (delete-region (point) (line-beginning-position 2))
            (loki-assistant-health--insert-row (cdr update)))
        (goto-char (point-max))
        (unless (bolp) (insert "\n"))
        (insert "\n#+NAME: " loki-assistant-health--table "\n")
        (setq start (point))
        (loki-assistant-health--insert-row loki-assistant-health--header)
        (insert "|-\n")
        (setq end (point)))
      (goto-char end)
      (setq additions (nreverse additions))
      (when additions
        (unless (bolp) (insert "\n"))
        (mapc #'loki-assistant-health--insert-row additions))
      (goto-char start)
      (org-table-align))
    (+ (length additions) (length updates))))

(defun loki-assistant-health-write (date measurements)
  "将 DATE 当天的 MEASUREMENTS 写入健康日记并返回变更条数。
DATE 为 YYYY-MM-DD。每条测量是含 :metric、:time、:value、
:device-type、:device-id 和可选 :device-name 的 plist。
时间采用设备采集时的本地 HH:MM:SS，读数以既定单位的十进制字符串传入。
同一日期、指标、采集时间和设备标识的测量可以重复提交。"
  (let ((seen (make-hash-table :test 'equal))
        (bases (make-hash-table :test 'equal)) rows)
    (dolist (measurement measurements)
      (let* ((row (loki-assistant-health--row measurement))
             (key (loki-assistant-health--key row))
             (prior (gethash key seen)))
        (when (plist-member measurement :base-value)
          (let ((value (plist-get measurement :base-value)))
            (puthash key (when (stringp value)
                           (concat value " " (nth 2 (assoc (plist-get measurement :metric)
                                                           loki-assistant-health--metrics))))
                     bases)))
        (if prior
            (unless (equal (nth 2 row) (nth 2 prior))
              (user-error "同一笔健康测量提交了不同读数"))
          (puthash key row seen)
          (push row rows))))
    (let ((changed 0))
      (when rows
        (loki-assistant-daily-update-block
         date "health" "健康"
         (lambda (body)
           (loki-assistant-health--with-content body
             (setq changed (loki-assistant-health--merge (nreverse rows) bases))
             (org-with-wide-buffer (buffer-substring-no-properties (point-min) (point-max)))))))
      changed)))

(defun loki-assistant-health--huawei-weight (record sample)
  "将华为 RECORD 中的体重采样点 SAMPLE 转成带日期的测量。"
  (when-let*
      ((value (plist-get sample :value))
       (weight (pcase (plist-get sample :key)
                 ("WEIGHT_BODYWEIGHT"
                  (if (stringp value) (json-parse-string value :null-object nil) value))
                 ("WEIGHT_BODYFAT_BROAD"
                  (plist-get (json-parse-string value :object-type 'plist :null-object nil)
                             :bodyWeight)))))
    (let ((millis (plist-get sample :startTime))
          (zone (plist-get record :timeZone))
          (device (plist-get record :deviceCode)))
      (unless (and (numberp weight) (> weight 0) (integerp millis)
                   (stringp zone)
                   (string-match-p (rx string-start (any "+-")
                                       (or (seq (any "01") digit) (seq "2" (any "0-3")))
                                       (any "0-5") digit string-end)
                                   zone))
        (user-error "运动健康体重记录的读数、采集时间或时区无效"))
      (let* ((offset (* (if (eq (aref zone 0) ?-) -1 1)
                        (+ (* 3600 (string-to-number (substring zone 1 3)))
                           (* 60 (string-to-number (substring zone 3))))))
             (time (seconds-to-time (/ millis 1000)))
             (measurement
              (list :metric "body_weight" :time (format-time-string "%T" time offset)
                    :value (string-remove-suffix ".0" (number-to-string weight))
                    :device-type "huawei_health"
                    :device-id (if (integerp device) (number-to-string device) device)
                    :device-name "运动健康")))
        (loki-assistant-health--row measurement)
        (cons (format-time-string "%F" time offset) measurement)))))

(defun loki-assistant-health--huawei-activity (directory workbook)
  "读取 DIRECTORY 的每日活动。WORKBOOK 存在时使用 xlrd 解析汇总表。"
  (with-temp-buffer
    (let* ((program (if workbook "uv" "python3"))
           (args (when workbook
                   '("--no-config" "run" "--no-project" "--default-index"
                     "https://pypi.org/simple" "--with" "xlrd" "python")))
           (status (apply #'process-file program nil (list t nil) nil
                          (append args (list loki-assistant-health--huawei-activity-script
                                             (expand-file-name directory))))))
      (unless (eq status 0)
        (user-error "无法读取运动健康每日活动汇总"))
      (goto-char (point-min))
      (json-parse-buffer :array-type 'list))))

(defun loki-assistant-health-import-huawei (directory)
  "导入 DIRECTORY 中的体重、每日步数和活动热量，返回变更条数。"
  (interactive (list (read-directory-name "运动健康导出的解压目录: " nil nil t)))
  (let* ((export (if (equal (file-name-nondirectory (directory-file-name directory))
                             "Health detail data & description")
                     (file-name-directory (directory-file-name directory))
                   directory))
         (detail (expand-file-name "Health detail data & description" export))
         (files (directory-files (if (file-directory-p detail) detail directory) t
                                 (rx string-start "health detail data"
                                     (* digit) (optional "_" (+ digit)) ".json" string-end)))
         (days (make-hash-table :test 'equal))
         (workbook (file-exists-p
                    (expand-file-name
                     "SportsHealth data & desciption/user health daily samplestat.xls" export)))
         activity-detail
         (changed 0))
    (unless (or files workbook)
      (user-error "所选目录中找不到运动健康导出文件"))
    (dolist (file files)
      (with-temp-buffer
        (let ((coding-system-for-read 'utf-8-unix))
          (insert-file-contents file))
        (unless activity-detail
          (setq activity-detail (search-forward "\"SPORT_GOAL_ACHIEVEMENT_DATA\"" nil t))
          (goto-char (point-min)))
        ;; 只解析包含体重采样点的明细文件，避免反序列化大型运动数据。
        (when (re-search-forward (rx "\"" (or "WEIGHT_BODYWEIGHT" "WEIGHT_BODYFAT_BROAD") "\"")
                                 nil t)
          (goto-char (point-min))
          (dolist (record (json-parse-buffer :object-type 'plist :array-type 'list))
            (dolist (sample (plist-get record :samplePoints))
              (when-let* ((entry (loki-assistant-health--huawei-weight record sample)))
                (push (cdr entry) (gethash (car entry) days))))))))
    (when (or workbook activity-detail)
      (dolist (entry (loki-assistant-health--huawei-activity export workbook))
        (pcase-let ((`(,date ,steps ,calories) entry))
          (dolist (total (list (cons "steps" (number-to-string steps))
                               (cons "active_energy"
                                     (format "%d.%03d" (/ calories 1000) (% calories 1000)))))
            (push (list :metric (car total) :time "" :value (cdr total)
                        :device-type "huawei_health" :device-id "" :device-name "运动健康")
                  (gethash date days))))))
    (when (zerop (hash-table-count days))
      (user-error "运动健康导出中没有可导入的数据"))
    (dolist (date (sort (hash-table-keys days) #'string<))
      (cl-incf changed (loki-assistant-health-write date (nreverse (gethash date days)))))
    (when (called-interactively-p 'interactive)
      (message "运动健康导入完成，新增或更新 %d 条" changed))
    changed))

(defun loki-assistant-health--wire-measurement (row)
  "转换测量 ROW 为同步接口字段。"
  `((metric . ,(plist-get row :metric))
    (time . ,(plist-get row :time))
    (value . ,(plist-get row :value))
    (device_type . ,(plist-get row :device-type))
    (device_id . ,(plist-get row :device-id))
    (device_name . ,(plist-get row :device-name))))

(defun loki-assistant-health--day (date rows)
  "返回 DATE 的测量及其内容修订号。"
  (let* ((measurements (vconcat (mapcar #'loki-assistant-health--wire-measurement rows)))
         (revision (secure-hash 'sha256 (encode-coding-string
                                          (json-serialize measurements) 'utf-8))))
    `((date . ,date) (revision . ,revision) (measurements . ,measurements))))

(defun loki-assistant-health--list-days ()
  "返回存在可同步测量的日期及修订号。"
  (let (days)
    (loki-assistant-daily-read-blocks
     "health" "健康"
     (lambda (date content)
       (when-let* ((rows (loki-assistant-health--read-content content))
                   (day (loki-assistant-health--day date rows)))
         (push (seq-take day 2) days))))
    `((days . ,(vconcat (sort days (lambda (a b) (string< (cdar a) (cdar b)))))))))

(defun loki-assistant-health-request (file)
  "从 FILE 读取健康同步请求，返回 Base64 编码的 JSON 回执。"
  (let* ((request (condition-case nil
                      (with-temp-buffer
                        (let ((coding-system-for-read 'utf-8-unix))
                          (insert-file-contents file))
                        (json-parse-buffer :object-type 'plist :array-type 'list))
                    (error nil)))
         (date (plist-get request :date))
         (measurements (plist-get request :measurements))
         (reply
          (condition-case nil
              (cond
               ((equal (plist-get request :operation) "list_days")
                `((result . ,(loki-assistant-health--list-days))))
               ((and (equal (plist-get request :operation) "read_day") (stringp date))
                `((result . ,(loki-assistant-health--day date (loki-assistant-health-read date)))))
               ((and (stringp date) (consp measurements))
                  `((result
                     (changed .
                              ,(loki-assistant-health-write
                                date
                                (mapcar
                                 (lambda (row)
                                   (let ((measurement
                                          (list :metric (plist-get row :metric)
                                         :time (plist-get row :time)
                                         :value (plist-get row :value)
                                         :device-type (plist-get row :device_type)
                                         :device-id (plist-get row :device_id)
                                                :device-name (plist-get row :device_name))))
                                     (if (plist-member row :base)
                                         (plist-put measurement :base-value
                                                    (plist-get (plist-get row :base) :value))
                                       measurement)))
                                 measurements))))))
               (t '((error . "invalid-request"))))
            (loki-assistant-daily-conflict '((error . "health-daily-conflict")))
            (error '((error . "health-save-failed"))))))
    (base64-encode-string (encode-coding-string (json-serialize reply) 'utf-8) t)))

(provide 'loki-assistant-health)
;;; loki-assistant-health.el ends here
