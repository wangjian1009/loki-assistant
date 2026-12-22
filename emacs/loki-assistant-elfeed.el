;;; loki-assistant-elfeed.el --- elfeed RSS 阅读服务调度 -*- lexical-binding: t; -*-

;;; Commentary:

;; 接收 services elfeed 模块经 gateway 转发的 JSON 请求，调用 elfeed
;; 公开 API 完成订阅查询、条目查询、正文读取、阅读状态标记、批量标签
;; 变更和触发更新；不直接操作 elfeed 数据库文件。
;; 未读数与更新进度经 loki-assistant-monitor 的状态上报发布到状态中心。

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'subr-x)
(require 'elfeed)
(require 'elfeed-search)
(declare-function loki-assistant-status-set-value "loki-assistant-monitor")

(define-error 'loki-assistant-elfeed-error "elfeed 服务业务错误")

(defconst loki-assistant-elfeed--content-limit (* 16 1024 1024)
  "单条正文经 gateway 传输的最大字节数。")

(defun loki-assistant-elfeed--fail (code)
  "返回错误码 CODE 的失败回执。"
  (list (cons 'error code)))

(defun loki-assistant-elfeed--ok (result)
  "返回 RESULT 的成功回执。"
  (list (cons 'result result)))

(defun loki-assistant-elfeed--error (code)
  "以错误码 CODE 中断当前请求。"
  (signal 'loki-assistant-elfeed-error (list code)))

(defun loki-assistant-elfeed--invalid ()
  "以 invalid-request 中断当前请求。"
  (loki-assistant-elfeed--error "invalid-request"))

;;;; 条目标识

(defun loki-assistant-elfeed--clean-string (value)
  "去除字符串 VALUE 的文本属性并修复 unibyte UTF-8 字节串。
历史解析数据可能把 UTF-8 字节存成 unibyte 字符串，直接序列化会失败；
无法解码时返回原值。非字符串返回 nil。"
  (when (stringp value)
    (let ((clean (substring-no-properties value)))
      (if (or (multibyte-string-p clean)
              (not (string-match-p "[^\0-\177]" clean)))
          clean
        (condition-case nil
            (decode-coding-string clean 'utf-8)
          (error clean))))))

(defun loki-assistant-elfeed--entry-local-id (entry)
  "返回 ENTRY 对外的字符串标识。
新版 elfeed 的 id 为 (namespace . local) cons，旧数据为纯字符串。"
  (let ((id (elfeed-entry-id entry)))
    (loki-assistant-elfeed--clean-string (if (consp id) (cdr id) id))))

(defun loki-assistant-elfeed--entry-cursor-key (entry)
  "返回 ENTRY 用于游标边界比较的规范化 id。"
  (let ((id (elfeed-entry-id entry)))
    (if (consp id)
        (cons (loki-assistant-elfeed--clean-string (car id))
              (loki-assistant-elfeed--entry-local-id entry))
      (loki-assistant-elfeed--entry-local-id entry))))

(defvar loki-assistant-elfeed--id-map nil
  "local id 到完整 id 的映射缓存；数据库变化后置空重建。")

(defun loki-assistant-elfeed--id-map ()
  "返回 local id 到完整 id 的映射，必要时重建。
同一 local id 命中多个命名空间时保留较新的条目。"
  (or loki-assistant-elfeed--id-map
      (let ((map (make-hash-table :test 'equal)))
        (maphash
         (lambda (full entry)
           (let* ((local (loki-assistant-elfeed--entry-local-id entry))
                  (prev (gethash local map)))
             (when (or (null prev)
                       (> (elfeed-entry-date entry)
                          (elfeed-entry-date (gethash prev elfeed-db-entries))))
               (puthash local full map))))
         elfeed-db-entries)
        (setq loki-assistant-elfeed--id-map map))))

(defun loki-assistant-elfeed--find-entry (local-id)
  "按对外标识 LOCAL-ID 查找条目，不存在返回 nil。"
  (unless (stringp local-id)
    (loki-assistant-elfeed--invalid))
  (elfeed-db-ensure)
  (let ((full (gethash local-id (loki-assistant-elfeed--id-map))))
    (and full (gethash full elfeed-db-entries))))

;;;; 分页游标

(defun loki-assistant-elfeed--encode-cursor (entry)
  "把 ENTRY 的索引位置编码为不透明游标字符串。"
  (let* ((key (loki-assistant-elfeed--entry-cursor-key entry))
         (ns (and (consp key) (car key)))
         (local (if (consp key) (cdr key) key))
         (json (json-encode `((d . ,(elfeed-entry-date entry))
                              (n . ,(or ns ""))
                              (i . ,local))))
         (b64 (base64-encode-string (encode-coding-string json 'utf-8) t)))
    (replace-regexp-in-string
     "=" ""
     (replace-regexp-in-string
      "/" "_"
      (replace-regexp-in-string "+" "-" b64)))))

(defun loki-assistant-elfeed--decode-cursor (cursor)
  "解码游标 CURSOR，返回 plist；格式无效时按 invalid-request 中断。"
  (unless (stringp cursor)
    (loki-assistant-elfeed--invalid))
  (let ((plist
         (condition-case nil
             (let* ((b64 (replace-regexp-in-string
                          "_" "/"
                          (replace-regexp-in-string "-" "+" cursor)))
                    (b64 (concat b64 (make-string (% (- 4 (% (length b64) 4)) 4) ?=)))
                    (json (decode-coding-string (base64-decode-string b64) 'utf-8)))
               (json-parse-string json :object-type 'plist))
           (error nil))))
    (let ((date (plist-get plist :d))
          (ns (plist-get plist :n))
          (local (plist-get plist :i)))
      (unless (and (numberp date) (stringp ns) (stringp local))
        (loki-assistant-elfeed--invalid))
      (list :date date :ns ns :local local
            :cons (not (string-empty-p ns))))))

(defun loki-assistant-elfeed--after-cursor-p (bound entry)
  "ENTRY 在索引顺序（新到旧）中位于游标 BOUND 之后时返回非 nil。
顺序与 elfeed-db-compare 一致：date 降序，相同时按完整 id 的
打印表示降序。"
  (let ((date (elfeed-entry-date entry))
        (bdate (plist-get bound :date)))
    (or (< date bdate)
        (and (= date bdate)
             (let ((bid (if (plist-get bound :cons)
                            (cons (plist-get bound :ns) (plist-get bound :local))
                          (plist-get bound :local))))
               (string> (prin1-to-string bid)
                        (prin1-to-string
                         (loki-assistant-elfeed--entry-cursor-key entry))))))))

;;;; 筛选

(defun loki-assistant-elfeed--make-predicate (filter)
  "把结构化 FILTER plist 编译为条目断言；字段非法时中断。
FILTER 为 nil 时返回恒真断言。"
  (if (null filter)
      (lambda (_entry) t)
    (unless (listp filter)
      (loki-assistant-elfeed--invalid))
    (let* ((feed-id (plist-get filter :feed_id))
           (tag-vector (plist-get filter :tag))
           (unread (plist-get filter :unread))
           (q (plist-get filter :q))
           (since (plist-get filter :since))
           (until (plist-get filter :until))
           (wanted
            (cond
             ((null tag-vector) nil)
             ((vectorp tag-vector)
              (cl-loop for tag across tag-vector
                       unless (and (stringp tag) (not (string-empty-p tag)))
                       do (loki-assistant-elfeed--invalid)
                       collect (downcase tag)))
             (t (loki-assistant-elfeed--invalid))))
           (needle (cond ((null q) nil)
                         ((stringp q)
                          (let ((trimmed (string-trim q)))
                            (when (string-empty-p trimmed)
                              (loki-assistant-elfeed--invalid))
                            (downcase trimmed)))
                         (t (loki-assistant-elfeed--invalid)))))
      (when (and feed-id (not (stringp feed-id)))
        (loki-assistant-elfeed--invalid))
      (when (and unread (not (memq unread '(t :false))))
        (loki-assistant-elfeed--invalid))
      (dolist (value (list since until))
        (when (and value (not (numberp value)))
          (loki-assistant-elfeed--invalid)))
      (lambda (entry)
        (and (or (null feed-id)
                 (equal (elfeed-entry-feed-id entry) feed-id))
             (or (null unread)
                 (eq (and (memq 'unread (elfeed-entry-tags entry)) t)
                     (eq unread t)))
             (or (null wanted)
                 (cl-every
                  (lambda (want)
                    (cl-some (lambda (tag)
                               (string= (downcase (symbol-name tag)) want))
                             (elfeed-entry-tags entry)))
                  wanted))
             (or (null needle)
                 (let ((title (elfeed-entry-title entry)))
                   (and title (search needle (downcase title)))))
             (or (null since) (>= (elfeed-entry-date entry) since))
             (or (null until) (<= (elfeed-entry-date entry) until)))))))

(defun loki-assistant-elfeed--filter-entries (filter)
  "返回满足 FILTER 的全部条目，按索引顺序排列。"
  (let ((predicate (loki-assistant-elfeed--make-predicate filter))
        (found nil))
    (elfeed-db-visit (entry)
      (when (funcall predicate entry)
        (push entry found)))
    (nreverse found)))

;;;; 序列化

(defun loki-assistant-elfeed--author-name (author)
  "从 elfeed 作者数据 AUTHOR 中提取显示名，无法提取返回 nil。"
  (cond
   ((stringp author) (loki-assistant-elfeed--clean-string author))
   ((keywordp (car-safe author))
    (or (plist-get author :name) (plist-get author :email)))
   ((consp author) (loki-assistant-elfeed--author-name (car author)))
   (t nil)))

(defun loki-assistant-elfeed--feed-title (feed-id)
  "返回 FEED-ID 对应订阅的标题，缺失返回 nil。"
  (let ((feed (gethash feed-id elfeed-db-feeds)))
    (and feed
         (or (loki-assistant-elfeed--clean-string (elfeed-feed-title feed))
             (loki-assistant-elfeed--clean-string (elfeed-meta feed :title))))))

(defun loki-assistant-elfeed--entry-summary (entry &optional extra)
  "把 ENTRY 序列化为列表接口的摘要结构。
EXTRA 为 include 请求生成的附加字段 alist，无请求时传 nil 使键缺席。"
  (append
   `((id . ,(loki-assistant-elfeed--entry-local-id entry))
     (title . ,(or (loki-assistant-elfeed--clean-string (elfeed-entry-title entry)) ""))
     (link . ,(or (loki-assistant-elfeed--clean-string (elfeed-entry-link entry)) :null))
     (date . ,(floor (elfeed-entry-date entry)))
     (feed_id . ,(loki-assistant-elfeed--clean-string (elfeed-entry-feed-id entry)))
     (feed_title . ,(or (loki-assistant-elfeed--feed-title (elfeed-entry-feed-id entry)) :null))
     (tags . ,(vconcat (mapcar #'symbol-name (elfeed-entry-tags entry))))
     (has_enclosures . ,(if (elfeed-entry-enclosures entry) t :false)))
   extra))

(defconst loki-assistant-elfeed--summary-limit 200
  "列表摘要的最大字符数。")

(defun loki-assistant-elfeed--plain-text (content limit)
  "把正文 CONTENT 折叠为至多 LIMIT 字符的纯文本摘要。"
  (let ((text
         (with-temp-buffer
           (insert content)
           (goto-char (point-min))
           (while (re-search-forward
                   "<\\(script\\|style\\)[^>]*>\\(?:.\\|\n\\)*?</\\1[^>]*>" nil t)
             (replace-match "" t t))
           (goto-char (point-min))
           (while (re-search-forward
                   "</?\\(p\\|div\\|br\\|li\\|tr\\|h[1-6]\\|blockquote\\)[^>]*>" nil t)
             (replace-match "\n" t t))
           (goto-char (point-min))
           (while (re-search-forward "<[^>]+>" nil t)
             (replace-match "" t t))
           (goto-char (point-min))
           (while (re-search-forward "&\\(amp\\|lt\\|gt\\|quot\\|#39\\|nbsp\\);" nil t)
             (replace-match
              (cdr (assoc-string
                    (match-string 1)
                    '(("amp" . "&") ("lt" . "<") ("gt" . ">")
                      ("quot" . "\"") ("#39" . "'") ("nbsp" . " "))))
              t t))
           (goto-char (point-min))
           (while (re-search-forward "[ \t\r\n]+" nil t)
             (replace-match " " t t))
           (string-trim (buffer-string)))))
    (if (> (length text) limit) (substring text 0 limit) text)))

(defun loki-assistant-elfeed--first-image (html)
  "返回 HTML 中首个 http(s) 图片地址；没有或过长返回 nil。"
  (let ((case-fold-search t)
        (pos 0))
    (catch 'found
      (while (string-match "<img[^>]*[[:space:]]src=[\"']\\([^\"']+\\)[\"']" html pos)
        (let ((url (match-string 1 html)))
          (when (and (string-prefix-p "http" url)
                     (<= (length (encode-coding-string url 'utf-8)) 2048))
            (throw 'found url))
          (setq pos (match-end 0))))
      nil)))

(defun loki-assistant-elfeed--normalize-includes (value)
  "校验 include 数组 VALUE，返回去重后的字符串列表；非法时中断。"
  (cond
   ((null value) nil)
   ((not (vectorp value)) (loki-assistant-elfeed--invalid))
   (t (let ((result nil))
        (cl-loop for item across value
                 unless (member item '("summary" "thumbnail"))
                 do (loki-assistant-elfeed--invalid)
                 do (cl-pushnew item result :test #'equal))
        (nreverse result)))))

(defun loki-assistant-elfeed--entry-extras (entry includes)
  "按 INCLUDES 对单条 ENTRY 解引用正文生成附加字段；失败按 null。"
  (let ((extra nil)
        (html (eq (elfeed-entry-content-type entry) 'html))
        (text (condition-case nil
                  (let ((content (elfeed-entry-content entry)))
                    (and content (elfeed-deref content)))
                (error nil))))
    (when (member "summary" includes)
      (push (cons 'summary
                  (if (stringp text)
                      (loki-assistant-elfeed--plain-text
                       text loki-assistant-elfeed--summary-limit)
                    :null))
            extra))
    (when (member "thumbnail" includes)
      (push (cons 'thumbnail
                  (if (and html (stringp text))
                      (or (loki-assistant-elfeed--first-image text) :null)
                    :null))
            extra))
    (nreverse extra)))

(defun loki-assistant-elfeed--enclosure-json (enclosure)
  "把单个 ENCLOSURE 序列化为 JSON 结构；无法识别时返回 nil。"
  (let ((url (cond ((listp enclosure) (nth 0 enclosure))
                   ((keywordp (car-safe enclosure)) (plist-get enclosure :url)))))
    (when (stringp url)
      (let ((type (cond ((listp enclosure) (nth 1 enclosure))
                        ((keywordp (car-safe enclosure)) (plist-get enclosure :type))))
            (size (cond ((listp enclosure) (nth 2 enclosure))
                        ((keywordp (car-safe enclosure)) (plist-get enclosure :length)))))
        `((url . ,(loki-assistant-elfeed--clean-string url))
          (type . ,(or (loki-assistant-elfeed--clean-string type) :null))
          (length . ,(if (and (stringp size) (string-match-p "\\`[0-9]+\\'" size))
                         (string-to-number size)
                       (or (and (numberp size) size) :null))))))))

;;;; 业务操作

(defun loki-assistant-elfeed--list-feeds ()
  "返回全部订阅及其未读统计，保持订阅配置顺序。"
  (elfeed-db-ensure)
  (let ((stats (make-hash-table :test 'equal)))
    (elfeed-db-visit (entry)
      (let* ((feed-id (elfeed-entry-feed-id entry))
             (row (or (gethash feed-id stats)
                      (puthash feed-id (vector 0 0 nil) stats))))
        (cl-incf (aref row 0))
        (when (memq 'unread (elfeed-entry-tags entry))
          (cl-incf (aref row 1)))
        (when (or (null (aref row 2))
                  (> (elfeed-entry-date entry) (aref row 2)))
          (aset row 2 (elfeed-entry-date entry)))))
    (loki-assistant-elfeed--ok
     `((feeds .
              ,(vconcat
                (cl-loop for url in (elfeed-feed-list t)
                         for feed = (gethash url elfeed-db-feeds)
                         for row = (gethash url stats)
                         collect
                         `((id . ,(loki-assistant-elfeed--clean-string url))
                           (title . ,(or (and feed (loki-assistant-elfeed--feed-title url)) :null))
                           (author . ,(or (and feed
                                               (loki-assistant-elfeed--author-name
                                                (elfeed-feed-author feed)))
                                          :null))
                           (tags . ,(vconcat (mapcar #'symbol-name
                                                     (elfeed-feed-autotags url))))
                           (unread_count . ,(if row (aref row 1) 0))
                           (entry_count . ,(if row (aref row 0) 0))
                           (last_entry_date . ,(if (and row (aref row 2))
                                                   (floor (aref row 2))
                                                 :null))))))))))

(defun loki-assistant-elfeed--list-entries (request)
  "按 REQUEST 中的筛选、limit 和 cursor 返回一页条目摘要。"
  (elfeed-db-ensure)
  (let* ((limit (plist-get request :limit))
         (cursor (plist-get request :cursor))
         (includes (loki-assistant-elfeed--normalize-includes
                    (plist-get request :include)))
         (predicate (loki-assistant-elfeed--make-predicate (plist-get request :filter)))
         (bound (and cursor (loki-assistant-elfeed--decode-cursor cursor)))
         (page nil))
    (unless (and (numberp limit) (>= limit 1) (<= limit 200))
      (loki-assistant-elfeed--invalid))
    (elfeed-db-visit (entry)
      (when (and (or (null bound)
                     (loki-assistant-elfeed--after-cursor-p bound entry))
                 (funcall predicate entry))
        (push entry page)
        (when (> (length page) limit)
          (elfeed-db-return))))
    (setq page (nreverse page))
    (let ((has-more (> (length page) limit)))
      (when has-more
        (setq page (butlast page)))
      ;; include 附加字段只对当页条目解引用正文，不做全库扫描。
      (loki-assistant-elfeed--ok
       `((entries . ,(vconcat
                      (mapcar (lambda (entry)
                                (loki-assistant-elfeed--entry-summary
                                 entry
                                 (and includes
                                      (loki-assistant-elfeed--entry-extras entry includes))))
                              page)))
         (has_more . ,(if has-more t :false))
         (next_cursor . ,(if has-more
                             (loki-assistant-elfeed--encode-cursor (car (last page)))
                           :null)))))))

(defun loki-assistant-elfeed--get-entry (local-id)
  "按对外标识 LOCAL-ID 返回条目详情与正文。"
  (let ((entry (loki-assistant-elfeed--find-entry local-id)))
    (unless entry
      (loki-assistant-elfeed--error "elfeed-entry-not-found"))
    (let* ((content (elfeed-entry-content entry))
           (text (and content (elfeed-deref content)))
           (type (if (eq (elfeed-entry-content-type entry) 'html)
                     "text/html"
                   "text/plain")))
      (when (and (stringp text)
                 (> (length (encode-coding-string text 'utf-8))
                    loki-assistant-elfeed--content-limit))
        (loki-assistant-elfeed--error "elfeed-content-too-large"))
      (loki-assistant-elfeed--ok
       `((entry . ,(append
                    (loki-assistant-elfeed--entry-summary entry)
                    `((content_type . ,type)
                      (content . ,(or (loki-assistant-elfeed--clean-string text) :null))
                      (enclosures .
                                  ,(vconcat
                                    (delq nil
                                          (mapcar #'loki-assistant-elfeed--enclosure-json
                                                  (elfeed-entry-enclosures entry)))))))))))))

(defun loki-assistant-elfeed--set-read (local-id read)
  "把 LOCAL-ID 对应条目的阅读状态设为 READ。"
  (unless (memq read '(t :false))
    (loki-assistant-elfeed--invalid))
  (let ((entry (loki-assistant-elfeed--find-entry local-id)))
    (unless entry
      (loki-assistant-elfeed--error "elfeed-entry-not-found"))
    (if (eq read t)
        (elfeed-untag entry 'unread)
      (elfeed-tag entry 'unread))
    (loki-assistant-elfeed--ok
     `((id . ,local-id) (read . ,(if (eq read t) t :false))))))

(defun loki-assistant-elfeed--normalize-tags (tags)
  "校验标签数组 TAGS 并转换为小写 symbol 列表。"
  (cond
   ((null tags) nil)
   ((not (vectorp tags)) (loki-assistant-elfeed--invalid))
   (t (cl-loop for tag across tags
               unless (and (stringp tag)
                           (not (string-empty-p tag))
                           (not (string-match-p "[[:space:][:cntrl:]]" tag))
                           (<= (length (encode-coding-string tag 'utf-8)) 64))
               do (loki-assistant-elfeed--invalid)
               collect (intern (downcase tag))))))

(defun loki-assistant-elfeed--patch-tags (request)
  "按 REQUEST 中的 ids 或 filter 批量增删标签，返回实际变更条数。"
  (elfeed-db-ensure)
  (let* ((ids (plist-get request :ids))
         (filter (plist-get request :filter))
         (add (loki-assistant-elfeed--normalize-tags (plist-get request :add_tags)))
         (remove (loki-assistant-elfeed--normalize-tags (plist-get request :remove_tags)))
         (entries
          (cond
           ((and ids filter) (loki-assistant-elfeed--invalid))
           (ids
            (unless (and (vectorp ids) (> (length ids) 0) (<= (length ids) 500))
              (loki-assistant-elfeed--invalid))
            (cl-loop for local across ids
                     for entry = (loki-assistant-elfeed--find-entry local)
                     unless entry
                     do (loki-assistant-elfeed--error "elfeed-entry-not-found")
                     collect entry))
           (filter (loki-assistant-elfeed--filter-entries filter))
           (t (loki-assistant-elfeed--invalid)))))
    (unless (or add remove)
      (loki-assistant-elfeed--invalid))
    (when (cl-intersection add remove :test #'eq)
      (loki-assistant-elfeed--invalid))
    (let ((changed nil))
      (when (and entries add)
        (setq changed (append (apply #'elfeed-tag entries add) changed)))
      (when (and entries remove)
        (setq changed (append (apply #'elfeed-untag entries remove) changed)))
      (let ((seen (make-hash-table :test 'equal))
            (count 0))
        (dolist (entry changed)
          (let ((id (elfeed-entry-id entry)))
            (unless (gethash id seen)
              (puthash id t seen)
              (cl-incf count))))
        (loki-assistant-elfeed--ok `((updated . ,count)))))))

(defun loki-assistant-elfeed--update (request)
  "按 REQUEST 触发全部或单个订阅更新，返回入队后的队列状态。"
  (elfeed-db-ensure)
  (let ((feed-id (plist-get request :feed_id)))
    (when (and feed-id (not (stringp feed-id)))
      (loki-assistant-elfeed--invalid))
    (when (> (elfeed-queue-count-total) 0)
      (loki-assistant-elfeed--error "elfeed-update-in-progress"))
    (if feed-id
        (progn
          (unless (member feed-id (elfeed-feed-list t))
            (loki-assistant-elfeed--error "elfeed-feed-not-found"))
          (elfeed-update-feed feed-id))
      (condition-case nil
          (elfeed-update)
        (user-error (loki-assistant-elfeed--error "elfeed-update-in-progress"))))
    (loki-assistant-elfeed--schedule-status-refresh)
    (loki-assistant-elfeed--ok
     `((updating . t) (pending_feeds . ,(elfeed-queue-count-total))))))

;;;; 状态中心发布

(defvar loki-assistant-elfeed--status-timer nil
  "合并状态刷新的延迟定时器。")

(defvar loki-assistant-elfeed--status-published nil
  "数据库就绪后是否已发布过初始状态。")

(defun loki-assistant-elfeed--schedule-status-refresh ()
  "合并短时间内的多次变化，延迟刷新一次状态。"
  (setq loki-assistant-elfeed--id-map nil)
  (when loki-assistant-elfeed--status-timer
    (cancel-timer loki-assistant-elfeed--status-timer))
  (setq loki-assistant-elfeed--status-timer
        (run-at-time 0.5 nil #'loki-assistant-elfeed--publish-status)))

(defun loki-assistant-elfeed--publish-status ()
  "统计未读数与更新进度并写入状态存储；数据库未加载时跳过。
未读数按 `elfeed-search-filter' 过滤后的条目统计，与 elfeed
界面 header 显示的未读数同口径，过滤器配置变更后自动跟随。"
  (setq loki-assistant-elfeed--status-timer nil)
  (when (and (boundp 'elfeed-db) elfeed-db
             (require 'loki-assistant-monitor nil t))
    (let ((unread 0))
      (dolist (entry (elfeed-search-entries elfeed-search-filter))
        (when (memq 'unread (elfeed-entry-tags entry))
          (cl-incf unread)))
      (loki-assistant-status-set-value 'elfeed 'unread_count unread)
      (loki-assistant-status-set-value
       'elfeed 'update
       `((updating . ,(if (> (elfeed-queue-count-total) 0) t :false))
         (pending_feeds . ,(elfeed-queue-count-total))
         (last_update . ,(floor (elfeed-db-last-update)))))
      (setq loki-assistant-elfeed--status-published t))))

(defun loki-assistant-elfeed--on-db-updated ()
  "数据库条目变化后失效标识缓存并刷新状态。"
  (loki-assistant-elfeed--schedule-status-refresh))

(defun loki-assistant-elfeed--on-tags-changed (&rest _ignored)
  "标签 hook 在变更生效前调用，推迟到下一轮事件循环再统计。"
  (run-at-time 0 nil #'loki-assistant-elfeed--schedule-status-refresh))

(add-hook 'elfeed-db-update-hook #'loki-assistant-elfeed--on-db-updated)
(add-hook 'elfeed-update-hook #'loki-assistant-elfeed--on-tags-changed)
(add-hook 'elfeed-tag-hook #'loki-assistant-elfeed--on-tags-changed)
(add-hook 'elfeed-untag-hook #'loki-assistant-elfeed--on-tags-changed)

;;;; 打开阅读界面

(defun loki-assistant-elfeed--focus-frame ()
  "选中可用于显示 elfeed 的图形 frame。"
  (let ((frame (or (and (display-graphic-p) (selected-frame))
                   (seq-find #'display-graphic-p (frame-list))
                   (make-frame '((window-system . ns))))))
    (select-frame frame)
    (make-frame-visible frame)
    (select-frame-set-input-focus frame)
    frame))

(defun loki-assistant-elfeed-open ()
  "在图形 frame 中打开 elfeed 阅读界面，供 services gateway 调用。
推迟到下一轮事件循环执行，避免数据库冷加载阻塞本次求值。"
  (run-at-time 0 nil
               (lambda ()
                 (condition-case err
                     (with-selected-frame (loki-assistant-elfeed--focus-frame)
                       (elfeed))
                   (error (message "打开 elfeed 失败：%s" (error-message-string err))))))
  t)

;;;; gateway 请求入口

(defun loki-assistant-elfeed-request (file)
  "处理 gateway 暂存于 FILE 的 JSON 请求。
详情请求可指定已创建的响应文件，写入 UTF-8 JSON 后返回 t；
其他请求返回 Base64 编码的 JSON。"
  (let* (reply-file
         (reply
          (condition-case failure
              (with-temp-buffer
                (let ((coding-system-for-read 'utf-8-unix))
                  (insert-file-contents file))
                (let ((request (json-parse-buffer :object-type 'plist)))
                  (pcase (plist-get request :operation)
                    ("list_feeds" (loki-assistant-elfeed--list-feeds))
                    ("list_entries" (loki-assistant-elfeed--list-entries request))
                    ("get_entry"
                     (let ((output (plist-get request :reply_file)))
                       (when (and (stringp output) (file-name-absolute-p output)
                                  (file-regular-p output) (not (file-symlink-p output)))
                         (setq reply-file output)))
                     (loki-assistant-elfeed--get-entry (plist-get request :id)))
                    ("set_read"
                     (loki-assistant-elfeed--set-read (plist-get request :id)
                                                      (plist-get request :read)))
                    ("patch_tags" (loki-assistant-elfeed--patch-tags request))
                    ("update" (loki-assistant-elfeed--update request))
                    (_ (loki-assistant-elfeed--fail "invalid-request")))))
            (loki-assistant-elfeed-error
             (loki-assistant-elfeed--fail (cadr failure)))
            (error (loki-assistant-elfeed--fail "invalid-request")))))
    ;; 数据库就绪后的首个请求补发初始状态。
    (when (and (not loki-assistant-elfeed--status-published)
               (boundp 'elfeed-db) elfeed-db)
      (loki-assistant-elfeed--schedule-status-refresh))
    (let ((json (json-serialize reply)))
      (if reply-file
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region json nil reply-file nil 'silent)
            t)
        (base64-encode-string (encode-coding-string json 'utf-8) t)))))

(provide 'loki-assistant-elfeed)
;;; loki-assistant-elfeed.el ends here
