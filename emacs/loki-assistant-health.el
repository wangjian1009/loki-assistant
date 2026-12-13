;;; loki-assistant-health.el --- 读写日记中的健康记录 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'org-table)
(require 'seq)
(require 'subr-x)
(require 'loki-assistant-daily)

(defconst loki-assistant-health--table "health_measurements")
(defconst loki-assistant-health--header '("指标" "采集时间" "读数" "来源"))
(defconst loki-assistant-health--measurement-title "健康测量")
(defconst loki-assistant-health--workout-title "锻炼")
(defconst loki-assistant-health--workout-table "health_workouts")
(defconst loki-assistant-health--workout-header
  '("运动" "开始" "结束" "运动时长" "距离" "消耗" "平均心率" "最高心率" "来源"))
(defconst loki-assistant-health--medication-title "服药记录")
(defconst loki-assistant-health--medication-table "health_medications")
(defconst loki-assistant-health--medication-header
  '("计划时间" "实际服药时间" "药品" "数量" "单位"))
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

(defun loki-assistant-health--source-key (source)
  "从 SOURCE 链接提取来源标识。"
  (when (and source
             (string-match (rx string-start "[[health:" (group (+ (not (any "]")))) "]")
                           source))
    (match-string 1 source)))

(defun loki-assistant-health--key (row)
  "从 ROW 提取指标、采集时间和设备链接。"
  (when-let* (((= (length row) 4))
              (source (loki-assistant-health--source-key (nth 3 row))))
    (list (car row) (cadr row) source)))

(defun loki-assistant-health--workout-key (row)
  "从 ROW 提取运动的开始时间和来源标识。"
  (when-let* (((= (length row) 9))
              (source (loki-assistant-health--source-key (nth 8 row))))
    (list (cadr row) source)))

(defun loki-assistant-health--insert-row (row)
  "在当前位置写入表格 ROW。"
  (insert "| " (string-join row " | ") " |\n"))

(defun loki-assistant-health--table-element (name)
  "返回当前健康块直属正文中名为 NAME 的表。"
  (let ((tables
         (org-element-map (org-element-parse-buffer 'greater-element) 'table
           (lambda (table)
             (when (and (eq (org-element-type (org-element-property :parent table)) 'section)
                        (equal (org-element-property :name table) name))
               table)))))
    (when (cdr tables)
      (user-error "同一健康块中存在多个 %s 表" name))
    (car tables)))

(defun loki-assistant-health--table-rows (name header)
  "读取当前位置的 NAME 表并验证 HEADER。"
  (let ((rows (org-table-to-lisp)))
    (unless (equal (car rows) header)
      (user-error "%s 的表头无效" name))
    (cdr rows)))

(defmacro loki-assistant-health--with-content (content &rest body)
  "在临时 Org 缓冲区中以 CONTENT 的直属正文为范围执行 BODY。"
  (declare (indent 1))
  `(with-temp-buffer
     (insert (or ,content ""))
     (delay-mode-hooks (org-mode))
     (let* ((element (car (org-element-contents (org-element-parse-buffer 'greater-element))))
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
   (loki-assistant-daily-read-block date "health" loki-assistant-health--measurement-title)))

(defun loki-assistant-health--read-content (content)
  "解析 CONTENT 中的测量表。"
  (loki-assistant-health--with-content content
    (when-let* ((table (loki-assistant-health--table-element loki-assistant-health--table)))
      (goto-char (org-element-property :post-affiliated table))
      (delq nil (mapcar #'loki-assistant-health--measurement
                        (loki-assistant-health--table-rows
                         loki-assistant-health--table loki-assistant-health--header))))))

(defun loki-assistant-health--merge-table (name header rows row-key merge-row)
  "将 ROWS 合并到 NAME 表，返回 (新增数 . 更新数)。
HEADER 为表头，ROW-KEY 提取行标识。MERGE-ROW 根据新行和原行返回写入内容。"
  (let* ((table (loki-assistant-health--table-element name))
         (existing (make-hash-table :test 'equal))
         updates additions start end)
    (when table
      (goto-char (org-element-property :post-affiliated table))
      (setq start (point) end (copy-marker (org-table-end) t))
      (let ((contents (loki-assistant-health--table-rows name header)))
        (forward-line 1)
        (dolist (cells contents)
          (when-let* (((consp cells))
                      (key (funcall row-key cells)))
            (push (cons (point) cells) (gethash key existing)))
          (forward-line 1))))
    (dolist (row rows)
      (let* ((key (funcall row-key row))
             (matches (gethash key existing))
             (old-row (cdar matches)))
        (when (cdr matches)
          (signal 'loki-assistant-daily-conflict
                  (list (format "%s 表中存在多条相同标识的记录" name))))
        (let ((merged (funcall merge-row row old-row)))
          (cond
           ((null matches) (push merged additions))
           ((not (equal merged old-row))
            (push (cons (caar matches) merged) updates))))))
    (when (or additions updates)
      (if table
          (dolist (update (sort updates (lambda (a b) (> (car a) (car b)))))
            (goto-char (car update))
            (delete-region (point) (line-beginning-position 2))
            (loki-assistant-health--insert-row (cdr update)))
        (goto-char (point-max))
        (unless (bolp) (insert "\n"))
        (insert "\n#+NAME: " name "\n")
        (setq start (point))
        (loki-assistant-health--insert-row header)
        (insert "|-\n")
        (setq end (point)))
      (goto-char end)
      (setq additions (nreverse additions))
      (when additions
        (unless (bolp) (insert "\n"))
        (mapc #'loki-assistant-health--insert-row additions))
      (goto-char start)
      (org-table-align))
    (cons (length additions) (length updates))))

(defun loki-assistant-health--medication-cell (value)
  "将 VALUE 编码为一行 Org 表格中的单个单元格。"
  (replace-regexp-in-string
   (rx (or (any "\\|") cntrl))
   (lambda (match)
     (pcase match
       ("|" "\\vert{}")
       ("\\" "\\backslash{}")
       (_ (format "\\x%02X{}" (aref match 0)))))
   value t t))

(defun loki-assistant-health--medication-row (medication)
  "将 MEDICATION 的确认信息转换为日记表格行。"
  (let ((scheduled (plist-get medication :scheduled-time))
        (taken (plist-get medication :taken-time))
        (name (plist-get medication :name))
        (quantity (plist-get medication :quantity))
        (unit (plist-get medication :unit)))
    (unless (and (stringp scheduled) (= (length scheduled) 5)
                 (string-match-p loki-assistant-health--time (concat scheduled ":00"))
                 (stringp taken) (string-match-p loki-assistant-health--time taken)
                 (stringp name) (not (string-blank-p name))
                 (stringp quantity) (string-match-p loki-assistant-health--value quantity)
                 (> (string-to-number quantity) 0)
                 (stringp unit) (not (string-blank-p unit)))
      (user-error "服药记录字段无效"))
    (list scheduled taken (loki-assistant-health--medication-cell name)
          quantity (loki-assistant-health--medication-cell unit))))

(defun loki-assistant-health--medication-key (row)
  "返回 ROW 的计划时间与药品名称。"
  (when (= (length row) 5)
    (list (car row) (nth 2 row))))

(defun loki-assistant-health--merge-medication (row old)
  "合并已确认的服药 ROW 与日记中的 OLD。"
  (when (and old
             (not (and (equal (seq-take row 3) (seq-take old 3))
                       (= (string-to-number (nth 3 row)) (string-to-number (nth 3 old)))
                       (equal (nth 4 row) (nth 4 old)))))
    (signal 'loki-assistant-daily-conflict '("同一时段的药品已有不同的服药记录")))
  (or old row))

(defun loki-assistant-health--medication-rows (medications)
  "验证 MEDICATIONS 并将重复行合并。"
  (let ((seen (make-hash-table :test 'equal))
        rows)
    (dolist (medication medications)
      (let* ((row (loki-assistant-health--medication-row medication))
             (key (loki-assistant-health--medication-key row)))
        (if-let* ((prior (gethash key seen)))
            (loki-assistant-health--merge-medication row prior)
          (puthash key row seen)
          (push row rows))))
    (nreverse rows)))

(defun loki-assistant-health--write-medications (date medications)
  "将 DATE 的 MEDICATIONS 合并到服药记录，返回新增条数。"
  (car (loki-assistant-health--write-day date nil nil medications)))

(defun loki-assistant-health--merge-measurement (row old bases)
  "根据 BASES 将测量 ROW 与 OLD 合并。"
  (let ((base (gethash (loki-assistant-health--key row) bases 'unconditional)))
    (when (and (not (eq base 'unconditional))
               (not (equal (nth 2 row) (nth 2 old)))
               (not (equal base (nth 2 old))))
      (signal 'loki-assistant-daily-conflict '("健康测量在电脑上已更改")))
    (cond
     ((null old) row)
     ((equal (nth 2 row) (nth 2 old)) old)
     (t (append (seq-take row 3) (nthcdr 3 old))))))

(defun loki-assistant-health-write (date measurements)
  "将 DATE 当天的 MEASUREMENTS 写入健康日记并返回变更条数。
DATE 为 YYYY-MM-DD。每条测量是含 :metric、:time、:value、
:device-type、:device-id 和可选 :device-name 的 plist。
时间采用设备采集时的本地 HH:MM:SS，读数以既定单位的十进制字符串传入。
同一日期、指标、采集时间和设备标识的测量可以重复提交。"
  (pcase-let ((`(,added . ,updated)
               (loki-assistant-health--write-day date measurements nil)))
    (+ added updated)))

(defun loki-assistant-health--write-day (date measurements workouts &optional medications sync)
  "合并 DATE 的 MEASUREMENTS、WORKOUTS 和 MEDICATIONS。
SYNC 非空时，已有运动摘要以日记为准。返回 (新增数 . 更新数)。"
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
    (let ((medication-rows (loki-assistant-health--medication-rows medications))
          (added 0)
          (updated 0)
          edits)
      (cl-flet ((edit (title name header table-rows row-key merge-row)
                  (when table-rows
                    (push (cons title
                                (lambda (body)
                                  (loki-assistant-health--with-content body
                                    (let ((counts (loki-assistant-health--merge-table
                                                   name header table-rows row-key merge-row)))
                                      (cons (org-with-wide-buffer (buffer-string)) counts)))))
                          edits))))
        (edit loki-assistant-health--measurement-title
              loki-assistant-health--table loki-assistant-health--header
              (nreverse rows) #'loki-assistant-health--key
              (lambda (row old) (loki-assistant-health--merge-measurement row old bases)))
        (edit loki-assistant-health--workout-title
              loki-assistant-health--workout-table loki-assistant-health--workout-header
              workouts #'loki-assistant-health--workout-key
              (lambda (row old) (if sync (or old row) row)))
        (edit loki-assistant-health--medication-title
              loki-assistant-health--medication-table loki-assistant-health--medication-header
              medication-rows #'loki-assistant-health--medication-key
              #'loki-assistant-health--merge-medication))
      (setq edits (nreverse edits))
      ;; 多个正文先各自预检，保存时按最新正文再次核对合并条件。
      (when (cdr edits)
        (dolist (edit edits)
          (funcall (cdr edit) (loki-assistant-daily-read-block date "health" (car edit)))))
      (dolist (edit edits)
        (loki-assistant-daily-update-block
         date "health" (car edit)
         (lambda (body)
           (pcase-let ((`(,replacement ,new . ,changed) (funcall (cdr edit) body)))
             (cl-incf added new)
             (cl-incf updated changed)
             replacement))))
      (cons added updated))))

(defun loki-assistant-health--huawei-zone-offset (zone)
  "将华为导出使用的 ZONE 时区偏移换算成秒。"
  (when (and (stringp zone)
             (string-match-p (rx string-start (any "+-")
                                 (or (seq (any "01") digit) (seq "2" (any "0-3")))
                                 (any "0-5") digit string-end)
                             zone))
    (* (if (eq (aref zone 0) ?-) -1 1)
       (+ (* 3600 (string-to-number (substring zone 1 3)))
          (* 60 (string-to-number (substring zone 3)))))))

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
          (offset (loki-assistant-health--huawei-zone-offset (plist-get record :timeZone)))
          (device (plist-get record :deviceCode)))
      (unless (and (numberp weight) (> weight 0) (integerp millis) offset)
        (user-error "运动健康体重记录的读数、采集时间或时区无效"))
      (let* ((time (seconds-to-time (/ millis 1000)))
             (measurement
              (list :metric "body_weight" :time (format-time-string "%T" time offset)
                    :value (string-remove-suffix ".0" (number-to-string weight))
                    :device-type "huawei_health"
                    :device-id (if (integerp device) (number-to-string device) device)
                    :device-name "运动健康")))
        (loki-assistant-health--row measurement)
        (cons (format-time-string "%F" time offset) measurement)))))

(defun loki-assistant-health--huawei-workout-type (code)
  "按华为运动类型 CODE 返回日记显示名。"
  (pcase code
    ((or 4 258) "户外跑步")
    ((or 5 257) "户外步行")
    ((or 102 262) "泳池游泳")
    ((or 117 279) "自由训练")
    (281 "室内步行")
    (_ (format "未识别（%d）" code))))

(defun loki-assistant-health--millisecond-suffix (millis)
  "为 MILLIS 的非零毫秒部分生成后缀。"
  (let ((fraction (% millis 1000)))
    (if (zerop fraction) "" (format ".%03d" fraction))))

(defun loki-assistant-health--workout-quantity (value divisor unit)
  "以 UNIT 表示 VALUE 除以 DIVISOR 后的值，缺失时返回空串。"
  (if (and (numberp value) (> value 0))
      (format "%s %s"
              (string-remove-suffix ".0" (number-to-string (/ value (float divisor))))
              unit)
    ""))

(defun loki-assistant-health--huawei-workout (record)
  "将华为运动 RECORD 转为 (日期 开始时间 行或跳过说明)。"
  (let* ((start (plist-get record :startTime))
         (end (plist-get record :endTime))
         (offset (loki-assistant-health--huawei-zone-offset (plist-get record :timeZone)))
         (code (plist-get record :subType))
         (summary (json-parse-string (plist-get record :summaryData) :object-type 'plist))
         (abnormal (plist-get summary :abnormalTrack)))
    (unless (and offset (integerp start) (> start 0) (integerp end) (> end start)
                 (integerp code))
      (user-error "运动健康记录的起止时间、时区或类型无效"))
    (let* ((date (format-time-string "%F" (/ start 1000) offset))
           (start-time (concat (format-time-string "%T" (/ start 1000) offset)
                               (loki-assistant-health--millisecond-suffix start)))
           (type (loki-assistant-health--huawei-workout-type code)))
      (list date start-time
            (if (and (integerp abnormal) (not (zerop abnormal)))
                (format "%s %s %s（%s）" date start-time type
                        (if (= abnormal 1) "配速异常" (format "轨迹异常 %d" abnormal)))
              (let* ((duration (plist-get summary :totalTime))
                     (end-date (format-time-string "%F" (/ end 1000) offset))
                     (end-time (concat (format-time-string "%T" (/ end 1000) offset)
                                       (loki-assistant-health--millisecond-suffix end))))
                (unless (and (integerp duration) (> duration 0))
                  (user-error "%s %s 的运动时长无效" date start-time))
                (list type start-time
                      (if (equal end-date date) end-time (concat end-date " " end-time))
                      (concat (format "%02d:%02d:%02d" (/ duration 3600000)
                                      (% (/ duration 60000) 60) (% (/ duration 1000) 60))
                              (loki-assistant-health--millisecond-suffix duration))
                      (loki-assistant-health--workout-quantity (plist-get summary :totalDistance) 1000 "km")
                      (loki-assistant-health--workout-quantity (plist-get summary :totalCalories) 1000 "kcal")
                      (loki-assistant-health--workout-quantity (plist-get summary :avgHeartRate) 1 "bpm")
                      (loki-assistant-health--workout-quantity (plist-get summary :maxHeartRate) 1 "bpm")
                      "[[health:huawei_health][运动健康]]")))))))

(defun loki-assistant-health--huawei-workouts (files)
  "读取 FILES 中的运动摘要，返回 (按天分组的行 . 跳过说明)。"
  (let ((seen (make-hash-table :test 'equal))
        (days (make-hash-table :test 'equal)) skipped)
    (dolist (file files)
      (with-temp-buffer
        (let ((coding-system-for-read 'utf-8-unix))
          (insert-file-contents file))
        (dolist (record (json-parse-buffer :object-type 'plist :array-type 'list))
          (when (eq (plist-get record :type) 30001)
            (pcase-let* ((`(,date ,start ,result) (loki-assistant-health--huawei-workout record))
                         (key (cons date start))
                         (previous (gethash key seen))
                         (modified (or (plist-get record :modifiedTime) 0)))
              (when (or (null previous) (>= modified (car previous)))
                (puthash key (cons modified result) seen)))))))
    (maphash (lambda (key value)
               (let ((result (cdr value)))
                 (if (stringp result)
                     (push result skipped)
                   (push result (gethash (car key) days)))))
             seen)
    (cons days (sort skipped #'string<))))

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

(defun loki-assistant-health--huawei-files (directory export prefix)
  "在 EXPORT 的 PREFIX 明细目录或 DIRECTORY 中查找华为 JSON 分片。"
  (let ((detail (expand-file-name (concat prefix " & description") export)))
    (directory-files (if (file-directory-p detail) detail directory) t
                     (rx string-start (literal (downcase prefix))
                         (* digit) (optional "_" (+ digit)) ".json" string-end))))

(defun loki-assistant-health-import-huawei (directory)
  "导入 DIRECTORY 中的体重、每日活动和单次运动，返回变更条数。"
  (interactive (list (read-directory-name "运动健康导出的解压目录: " nil nil t)))
  (let* ((export (if (member (file-name-nondirectory (directory-file-name directory))
                            '("Health detail data & description" "Motion path detail data & description"))
                     (file-name-directory (directory-file-name directory))
                   directory))
         (files (loki-assistant-health--huawei-files directory export "Health detail data"))
         (motion (loki-assistant-health--huawei-files directory export "Motion path detail data"))
         (days (make-hash-table :test 'equal))
         (workbook (file-exists-p
                    (expand-file-name
                     "SportsHealth data & desciption/user health daily samplestat.xls" export)))
         activity-detail
         (added 0)
         (updated 0))
    (unless (or files motion workbook)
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
    (pcase-let* ((`(,workouts . ,skipped) (loki-assistant-health--huawei-workouts motion))
                 (dates (delete-dups (append (hash-table-keys days) (hash-table-keys workouts)))))
      (unless (or dates skipped)
        (user-error "运动健康导出中没有可导入的数据"))
      (dolist (date (sort dates #'string<))
        (pcase-let ((`(,day-added . ,day-updated)
                     (loki-assistant-health--write-day
                      date (nreverse (gethash date days))
                      (sort (gethash date workouts) (lambda (a b) (string< (cadr a) (cadr b)))))))
          (cl-incf added day-added)
          (cl-incf updated day-updated)))
      (when (called-interactively-p 'interactive)
        (message "运动健康导入完成，新增 %d 条，更新 %d 条，跳过 %d 条%s"
                 added updated (length skipped)
                 (if skipped (concat "。" (string-join skipped "、")) ""))))
    (+ added updated)))

(defun loki-assistant-health--wire-measurement (row)
  "转换测量 ROW 为同步接口字段。"
  `((metric . ,(plist-get row :metric))
    (time . ,(plist-get row :time))
    (value . ,(plist-get row :value))
    (device_type . ,(plist-get row :device-type))
    (device_id . ,(plist-get row :device-id))
    (device_name . ,(plist-get row :device-name))))

(defun loki-assistant-health--read-workout-content (content)
  "返回 CONTENT 中运动表的同步记录。"
  (loki-assistant-health--with-content content
    (let ((name loki-assistant-health--workout-table))
      (when-let* ((table (loki-assistant-health--table-element name)))
        (goto-char (org-element-property :post-affiliated table))
        (cl-loop for row in (loki-assistant-health--table-rows
                             name loki-assistant-health--workout-header)
                 when (consp row)
                 collect
                 (pcase-let ((`(,activity ,start ,end ,duration ,distance ,energy ,average ,peak ,link)
                              row))
                   (unless (and link
                                (string-match
                                 (rx string-start "[[health:"
                                     (group (+ (not (any "]")))) "]["
                                     (group (+ (not (any "]")))) "]]" string-end)
                                 link))
                     (user-error "%s 存在无效来源" name))
                   (cl-flet ((optional (value) (if (string-empty-p value) :null value)))
                     `((activity . ,activity) (start_time . ,start) (end_time . ,end)
                       (duration . ,duration) (distance . ,(optional distance))
                       (energy . ,(optional energy)) (average_heart_rate . ,(optional average))
                       (max_heart_rate . ,(optional peak)) (source . ,(match-string 1 link))
                       (source_name . ,(match-string 2 link))))))))))

(defun loki-assistant-health--read-medication-content (content)
  "返回 CONTENT 中服药表的同步记录。"
  (loki-assistant-health--with-content content
    (when-let* ((table (loki-assistant-health--table-element loki-assistant-health--medication-table)))
      (goto-char (org-element-property :post-affiliated table))
      (cl-loop for row in (loki-assistant-health--table-rows
                           loki-assistant-health--medication-table loki-assistant-health--medication-header)
               when (consp row)
               collect
               (pcase-let ((`(,time ,taken ,name ,quantity ,unit) row))
                 (cl-flet ((decode (cell)
                             (replace-regexp-in-string
                              (rx "\\" (or "vert" "backslash" (seq "x" (= 2 xdigit))) "{}")
                              (lambda (match)
                                (pcase match
                                  ("\\vert{}" "|")
                                  ("\\backslash{}" "\\")
                                  (_ (char-to-string (string-to-number (substring match 2 4) 16)))))
                              cell t t)))
                   (let ((record (list :scheduled-time time :taken-time taken :name (decode name)
                                       :quantity quantity :unit (decode unit))))
                     (loki-assistant-health--medication-row record)
                     `((time . ,time) (taken_time . ,taken) (name . ,(plist-get record :name))
                       (quantity . ,quantity) (unit . ,(plist-get record :unit))))))))))

(defun loki-assistant-health--full-day (date measurements workouts medications)
  "把 DATE 中三类健康记录转成同步用的日期对象。"
  `((date . ,date)
    (measurements . ,(vconcat (mapcar #'loki-assistant-health--wire-measurement measurements)))
    (workouts . ,(vconcat workouts))
    (medication_records . ,(vconcat medications))))

(defun loki-assistant-health--stream-days (socket from through kind)
  "将 FROM 至 THROUGH 中匹配 KIND 的健康日期逐条写入本机 SOCKET。"
  (let* ((title-filter (pcase kind
                         ("measurements" "^健康测量$")
                         ("workouts" "^锻炼$")
                         ("medication_records" "^服药记录$")
                         (_ "^(健康测量|锻炼|服药记录)$")))
         search date seen measurements workouts medications
          (pipe (make-network-process
                 :name "loki-health-stream" :family 'local :service socket
                 :coding 'utf-8-unix :noquery t
                 :sentinel (lambda (process _event)
                             (when (and (not (process-live-p process))
                                        search (process-live-p search))
                               (delete-process search))))))
    (cl-labels
        ((send (event)
           (process-send-string pipe (concat (json-serialize event) "\n")))
         (flush-day ()
           (when (or measurements workouts medications)
             (send `((type . "day")
                     (day . ,(loki-assistant-health--full-day date measurements workouts medications)))))))
      (setq search
            (loki-assistant-daily-search-stream
             (append (list "--ascending" "--org-source" "--local-tag" "health"
                           "--title" title-filter)
                     (when from (list "--from" from))
                     (when through (list "--to" through)))
             (lambda (entry)
               (let ((next (alist-get 'date entry))
                     (title (alist-get 'title entry))
                     (body (alist-get 'body entry)))
                 (unless (and (stringp next) (stringp body)
                              (member title (list loki-assistant-health--measurement-title
                                                  loki-assistant-health--workout-title
                                                  loki-assistant-health--medication-title))
                              (or (null date) (not (string< next date))))
                   (error "org-daily 返回了无效的健康记录"))
                 (unless (equal next date)
                   (flush-day)
                   (setq date next seen nil measurements nil workouts nil medications nil))
                 (when (member title seen)
                   (signal 'loki-assistant-daily-conflict '("同一天有多个匹配的日记块")))
                 (push title seen)
                 (pcase title
                   ("健康测量" (setq measurements (loki-assistant-health--read-content body)))
                   ("锻炼" (setq workouts (loki-assistant-health--read-workout-content body)))
                   ("服药记录" (setq medications (loki-assistant-health--read-medication-content body))))))
             (lambda (failure)
               (when (process-live-p pipe)
                 (unwind-protect
                     (condition-case nil
                         (if failure
                             (let ((conflict (eq (car failure) 'loki-assistant-daily-conflict)))
                               (send `((type . "error")
                                       (code . ,(if conflict "health-daily-conflict" "health-save-failed"))
                                       (message . ,(if conflict "同一天有多个匹配的日记块"
                                                     "无法读取健康日记")))))
                           (flush-day)
                           (send '((type . "complete"))))
                       (error nil))
                   (delete-process pipe)))))))
    t))

(defun loki-assistant-health--measurement-from-wire (row)
  "将接口 ROW 转换为健康测量。"
  (let ((measurement (list :metric (plist-get row :metric)
                           :time (plist-get row :time)
                           :value (plist-get row :value)
                           :device-type (plist-get row :device_type)
                           :device-id (plist-get row :device_id)
                           :device-name (plist-get row :device_name))))
    (if (plist-member row :base)
        (plist-put measurement :base-value (plist-get (plist-get row :base) :value))
      measurement)))

(defun loki-assistant-health--workout-from-wire (row)
  "验证接口 ROW 并转换为锻炼表格行。"
  (let ((source (plist-get row :source))
        (source-name (plist-get row :source_name))
        (required (mapcar (lambda (key) (plist-get row key))
                          '(:activity :start_time :end_time :duration)))
        (optional (mapcar (lambda (key) (or (plist-get row key) ""))
                          '(:distance :energy :average_heart_rate :max_heart_rate))))
    (unless (and (cl-every (lambda (value)
                            (and (stringp value)
                                 (not (string-match-p (rx (or "|" cntrl)) value))))
                          (append required optional))
                 (cl-every (lambda (value)
                            (and (stringp value) (not (string-blank-p value))
                                 (not (string-match-p (rx (or (any "[]|") cntrl)) value))))
                          (list source source-name))
                 (not (string-blank-p (car required)))
                 (string-match-p (rx string-start (or (seq (any "01") digit) (seq "2" (any "0-3")))
                                     ":" (any "0-5") digit ":" (any "0-5") digit
                                     (optional "." (+ digit)) string-end)
                                 (cadr required)))
      (user-error "锻炼记录字段无效"))
    (append required optional (list (format "[[health:%s][%s]]" source source-name)))))

(defun loki-assistant-health--sync-day (date measurements workouts medications)
  "将 DATE 的三类健康记录写入同一篇日记并返回变更条数。"
  (pcase-let ((`(,added . ,updated)
               (loki-assistant-health--write-day
                date (mapcar #'loki-assistant-health--measurement-from-wire measurements)
                (mapcar #'loki-assistant-health--workout-from-wire workouts)
                (mapcar (lambda (row)
                          (list :scheduled-time (plist-get row :time)
                                :taken-time (plist-get row :taken_time)
                                :name (plist-get row :name)
                                :quantity (plist-get row :quantity)
                                :unit (plist-get row :unit)))
                        medications)
                t)))
    (+ added updated)))

(defun loki-assistant-health-request (file)
  "从 FILE 读取健康同步请求，返回 Base64 编码的 JSON 回执。"
  (let* ((request (condition-case nil
                      (with-temp-buffer
                        (let ((coding-system-for-read 'utf-8-unix))
                          (insert-file-contents file))
                          (json-parse-buffer :object-type 'plist :array-type 'list :null-object nil))
                    (error nil)))
         (date (plist-get request :date))
         (operation (plist-get request :operation))
         (measurements (plist-get request :measurements))
         (workouts (plist-get request :workouts))
         (medications (plist-get request :medication_records))
         (reply
          (condition-case nil
              (cond
               ((and (equal operation "stream_days")
                     (stringp (plist-get request :socket))
                     (member (plist-get request :kind) '(nil "measurements" "workouts" "medication_records")))
                `((result . ,(loki-assistant-health--stream-days
                              (plist-get request :socket)
                              (plist-get request :from) (plist-get request :through)
                              (plist-get request :kind)))))
               ((and (equal operation "sync_day") (stringp date)
                     (or (consp measurements) (consp workouts) (consp medications)))
                `((result (changed . ,(loki-assistant-health--sync-day date measurements workouts medications)))))
               ((and (null operation) (stringp date) (consp measurements))
                `((result (changed . ,(loki-assistant-health-write
                                       date (mapcar #'loki-assistant-health--measurement-from-wire measurements))))))
               (t '((error . "invalid-request"))))
            (loki-assistant-daily-conflict '((error . "health-daily-conflict")))
            (error '((error . "health-save-failed"))))))
    (base64-encode-string (encode-coding-string (json-serialize reply) 'utf-8) t)))

(provide 'loki-assistant-health)
;;; loki-assistant-health.el ends here
