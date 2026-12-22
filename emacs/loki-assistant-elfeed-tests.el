;;; loki-assistant-elfeed-tests.el --- elfeed 服务回归测试 -*- lexical-binding: t; -*-

;;; Code:

(require 'ert)
(require 'loki-assistant-elfeed)
(require 'loki-assistant-monitor)

(defmacro loki-assistant-elfeed-test--with-db (&rest body)
  "在临时 elfeed 数据库中执行 BODY，不触碰真实数据库。"
  (declare (indent 0))
  `(let* ((dir (make-temp-file "loki-elfeed-test-" t))
          (elfeed-db-directory dir)
          (elfeed-db nil)
          (elfeed-db-entries nil)
          (elfeed-db-feeds nil)
          (elfeed-db-index nil)
          (elfeed-feeds '(("https://a.example/feed" 技术)
                          "https://b.example/feed"))
          (loki-assistant-elfeed--id-map nil)
          (loki-assistant-elfeed--status-published nil))
     (unwind-protect
         (progn
           (elfeed-db-load)
           ,@body)
       (when elfeed-db--save-idle-timer
         (cancel-timer elfeed-db--save-idle-timer)
         (setq elfeed-db--save-idle-timer nil))
       (when loki-assistant-elfeed--status-timer
         (cancel-timer loki-assistant-elfeed--status-timer)
         (setq loki-assistant-elfeed--status-timer nil))
       (setq elfeed-db nil
             elfeed-db-entries nil
             elfeed-db-feeds nil
             elfeed-db-index nil
             loki-assistant-elfeed--id-map nil)
       (delete-directory dir t))))

(defun loki-assistant-elfeed-test--entry (feed-id local-id title date tags
                                                  &optional content content-type)
  "构造测试条目；id 采用新版 (namespace . local) 形态。"
  (elfeed-entry--create
   :id (cons (elfeed-url-to-namespace feed-id) local-id)
   :title title
   :link local-id
   :date date
   :content (or content (format "<p>%s</p>" title))
   :content-type content-type
   :tags tags
   :feed-id feed-id))

(defun loki-assistant-elfeed-test--call (request &optional reply-path)
  "把 alist REQUEST 写入临时文件调用请求入口并解析 JSON 回执。
提供 REPLY-PATH 时随请求下发响应文件路径，读取其中的 JSON。"
  (let* ((file (make-temp-file "loki-elfeed-req-" nil ".json"))
         (request (if reply-path
                      (append request (list (cons 'reply_file reply-path)))
                    request))
         result)
    (unwind-protect
        (progn
          (with-temp-file file
            (let ((json-null :null) (json-false :false))
              (insert (json-encode request))))
          (let ((reply (loki-assistant-elfeed-request file)))
            (setq result
                  (cond
                   ((stringp reply)
                    (json-parse-string
                     (decode-coding-string (base64-decode-string reply) 'utf-8)
                     :object-type 'plist))
                   ((eq reply t)
                    (should reply-path)
                    (json-parse-string
                     (with-temp-buffer
                       (let ((coding-system-for-read 'utf-8-unix))
                         (insert-file-contents reply-path))
                       (buffer-string))
                     :object-type 'plist))
                   (t (ert-fail "意外的请求入口返回值"))))))
      (delete-file file))
    result))

(defun loki-assistant-elfeed-test--seed ()
  "写入固定测试数据：a 源三条、b 源一条，覆盖排序与筛选。"
  (let ((feed-a (elfeed-db-get-feed "https://a.example/feed")))
    (setf (elfeed-feed-title feed-a) "A Blog"
          (elfeed-feed-author feed-a) "Author A"))
  (elfeed-db-add
   (list
    (loki-assistant-elfeed-test--entry
     "https://a.example/feed" "https://a.example/1" "Hello World" 100.0 '(unread))
    (loki-assistant-elfeed-test--entry
     "https://a.example/feed" "https://a.example/2" "Second" 200.0 nil)
    (loki-assistant-elfeed-test--entry
     "https://a.example/feed" "https://a.example/3" "hello again" 200.0 '(unread)
     nil 'html)
    (loki-assistant-elfeed-test--entry
     "https://b.example/feed" "https://b.example/4" "Fourth" 300.0 '(unread)))))

(ert-deftest loki-assistant-elfeed-test-list-feeds ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    (let* ((reply (loki-assistant-elfeed-test--call '((operation . "list_feeds"))))
           (feeds (plist-get (plist-get reply :result) :feeds)))
      (should (null (plist-get reply :error)))
      (should (= (length feeds) 2))
      (let ((first (aref feeds 0)))
        (should (equal (plist-get first :id) "https://a.example/feed"))
        (should (equal (plist-get first :title) "A Blog"))
        (should (equal (plist-get first :author) "Author A"))
        (should (equal (plist-get first :tags) ["技术"]))
        (should (= (plist-get first :unread_count) 2))
        (should (= (plist-get first :entry_count) 3))
        (should (= (plist-get first :last_entry_date) 200)))
      (let ((second (aref feeds 1)))
        (should (equal (plist-get second :id) "https://b.example/feed"))
        (should (equal (plist-get second :title) :null))
        (should (= (plist-get second :unread_count) 1))
        (should (= (plist-get second :entry_count) 1))))))

(ert-deftest loki-assistant-elfeed-test-list-entries-order-and-paging ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    ;; 无筛选：date 降序，同 date 按完整 id 打印表示降序（/3 在 /2 前）。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "list_entries") (limit . 2))))
           (result (plist-get reply :result))
           (entries (plist-get result :entries)))
      (should (equal (mapcar (lambda (e) (plist-get e :id))
                             (append entries nil))
                     '("https://b.example/4" "https://a.example/3")))
      (should (eq (plist-get result :has_more) t))
      (should (stringp (plist-get result :next_cursor)))
      ;; 用游标取下一页。
      (let* ((next (loki-assistant-elfeed-test--call
                    `((operation . "list_entries") (limit . 2)
                      (cursor . ,(plist-get result :next_cursor)))))
             (next-result (plist-get next :result))
             (next-entries (plist-get next-result :entries)))
        (should (equal (mapcar (lambda (e) (plist-get e :id))
                               (append next-entries nil))
                       '("https://a.example/2" "https://a.example/1")))
        (should (eq (plist-get next-result :has_more) :false))
        (should (eq (plist-get next-result :next_cursor) :null))))
    ;; 摘要字段完整。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "list_entries") (limit . 1))))
           (entry (aref (plist-get (plist-get reply :result) :entries) 0)))
      (should (equal (plist-get entry :title) "Fourth"))
      (should (equal (plist-get entry :link) "https://b.example/4"))
      (should (= (plist-get entry :date) 300))
      (should (equal (plist-get entry :feed_id) "https://b.example/feed"))
      (should (equal (plist-get entry :feed_title) :null))
      (should (equal (plist-get entry :tags) ["unread"]))
      (should (eq (plist-get entry :has_enclosures) :false)))))

(ert-deftest loki-assistant-elfeed-test-list-entries-filter ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    (cl-labels ((ids (filter)
                  (let* ((reply (loki-assistant-elfeed-test--call
                                 `((operation . "list_entries") (limit . 50)
                                   (filter . ,filter))))
                         (entries (plist-get (plist-get reply :result) :entries)))
                    (should (null (plist-get reply :error)))
                    (mapcar (lambda (e) (plist-get e :id)) (append entries nil)))))
      (should (equal (ids '((feed_id . "https://a.example/feed")))
                     '("https://a.example/3" "https://a.example/2"
                       "https://a.example/1")))
      (should (equal (ids '((unread . t)))
                     '("https://b.example/4" "https://a.example/3"
                       "https://a.example/1")))
      (should (equal (ids '((unread . :false)))
                     '("https://a.example/2")))
      (should (equal (ids '((q . " hello ")))
                     '("https://a.example/3" "https://a.example/1")))
      (should (equal (ids '((tag . ["unread"])))
                     '("https://b.example/4" "https://a.example/3"
                       "https://a.example/1")))
      (should (equal (ids '((since . 200)))
                     '("https://b.example/4" "https://a.example/3"
                       "https://a.example/2")))
      (should (equal (ids '((until . 100)))
                     '("https://a.example/1")))
      ;; 无效筛选。
      (should (equal (plist-get
                      (loki-assistant-elfeed-test--call
                       '((operation . "list_entries") (limit . 10)
                         (filter . ((q . "  ")))))
                      :error)
                     "invalid-request"))
      (should (equal (plist-get
                      (loki-assistant-elfeed-test--call
                       '((operation . "list_entries") (limit . 10)
                         (cursor . "!!!not-base64!!!")))
                      :error)
                     "invalid-request")))))

(ert-deftest loki-assistant-elfeed-test-get-entry ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "get_entry") (id . "https://a.example/3"))))
           (entry (plist-get (plist-get reply :result) :entry)))
      (should (equal (plist-get entry :id) "https://a.example/3"))
      (should (equal (plist-get entry :title) "hello again"))
      (should (equal (plist-get entry :content_type) "text/html"))
      (should (equal (plist-get entry :content) "<p>hello again</p>"))
      (should (equal (plist-get entry :feed_title) "A Blog"))
      (should (equal (plist-get entry :enclosures) [])))
    ;; 不存在的 id。
    (should (equal (plist-get
                    (loki-assistant-elfeed-test--call
                     '((operation . "get_entry") (id . "https://a.example/404")))
                    :error)
                   "elfeed-entry-not-found"))
    ;; reply_file 分支：响应写入指定文件并返回 t。
    (let ((reply-path (make-temp-file "loki-elfeed-reply-" nil ".json")))
      (unwind-protect
          (let* ((reply (loki-assistant-elfeed-test--call
                         '((operation . "get_entry") (id . "https://a.example/1"))
                         reply-path))
                 (entry (plist-get (plist-get reply :result) :entry)))
            (should (equal (plist-get entry :content_type) "text/plain"))
            (should (equal (plist-get entry :content) "<p>Hello World</p>")))
        (delete-file reply-path)))))

(ert-deftest loki-assistant-elfeed-test-set-read ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    (let ((entry (loki-assistant-elfeed--find-entry "https://a.example/1")))
      ;; 标记已读。
      (let* ((reply (loki-assistant-elfeed-test--call
                     '((operation . "set_read") (id . "https://a.example/1")
                       (read . t))))
             (result (plist-get reply :result)))
        (should (equal (plist-get result :id) "https://a.example/1"))
        (should (eq (plist-get result :read) t))
        (should-not (memq 'unread (elfeed-entry-tags entry))))
      ;; 幂等重复。
      (should (null (plist-get (loki-assistant-elfeed-test--call
                                '((operation . "set_read")
                                  (id . "https://a.example/1") (read . t)))
                               :error)))
      ;; 恢复未读。
      (let ((reply (loki-assistant-elfeed-test--call
                    '((operation . "set_read") (id . "https://a.example/1")
                      (read . :false)))))
        (should (eq (plist-get (plist-get reply :result) :read) :false))
        (should (memq 'unread (elfeed-entry-tags entry))))
      ;; 未知 id 与非法 read。
      (should (equal (plist-get (loki-assistant-elfeed-test--call
                                 '((operation . "set_read") (id . "nope")
                                   (read . t)))
                                :error)
                     "elfeed-entry-not-found"))
      (should (equal (plist-get (loki-assistant-elfeed-test--call
                                 '((operation . "set_read")
                                   (id . "https://a.example/1")))
                                :error)
                     "invalid-request")))))

(ert-deftest loki-assistant-elfeed-test-patch-tags ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    ;; ids 模式：加星并标已读。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "patch_tags")
                     (ids . ["https://a.example/1" "https://a.example/3"])
                     (add_tags . ["Starred"]) (remove_tags . ["unread"]))))
           (entry (loki-assistant-elfeed--find-entry "https://a.example/1")))
      (should (= (plist-get (plist-get reply :result) :updated) 2))
      (should (memq 'starred (elfeed-entry-tags entry)))
      (should-not (memq 'unread (elfeed-entry-tags entry))))
    ;; 重复提交无变化，updated 为 0（starred 已存在且大小写归一）。
    (let ((reply (loki-assistant-elfeed-test--call
                  '((operation . "patch_tags")
                    (ids . ["https://a.example/1"])
                    (add_tags . ["starred"])))))
      (should (= (plist-get (plist-get reply :result) :updated) 0)))
    ;; ids 含未知条目时整体失败且不改动其他条目。
    (let ((reply (loki-assistant-elfeed-test--call
                  '((operation . "patch_tags")
                    (ids . ["https://b.example/4" "missing"])
                    (remove_tags . ["unread"])))))
      (should (equal (plist-get reply :error) "elfeed-entry-not-found"))
      (should (memq 'unread
                    (elfeed-entry-tags
                     (loki-assistant-elfeed--find-entry "https://b.example/4")))))
    ;; filter 模式：整个订阅全部已读。
    (let ((reply (loki-assistant-elfeed-test--call
                  '((operation . "patch_tags")
                    (filter . ((feed_id . "https://b.example/feed")
                               (unread . t)))
                    (remove_tags . ["unread"])))))
      (should (= (plist-get (plist-get reply :result) :updated) 1))
      (should-not (memq 'unread
                        (elfeed-entry-tags
                         (loki-assistant-elfeed--find-entry "https://b.example/4")))))
    ;; filter 匹配 0 条按成功处理。
    (let ((reply (loki-assistant-elfeed-test--call
                  '((operation . "patch_tags")
                    (filter . ((feed_id . "https://b.example/feed")
                               (unread . t)))
                    (remove_tags . ["unread"])))))
      (should (= (plist-get (plist-get reply :result) :updated) 0)))
    ;; 校验：ids 与 filter 同传、空变更、两侧同标签、非法标签。
    (dolist (request
             (list '((operation . "patch_tags") (ids . ["https://a.example/1"])
                     (filter . ((unread . t))) (add_tags . ["x"]))
                   '((operation . "patch_tags") (ids . ["https://a.example/1"]))
                   '((operation . "patch_tags") (ids . ["https://a.example/1"])
                     (add_tags . ["x"]) (remove_tags . ["X"]))
                   '((operation . "patch_tags") (ids . ["https://a.example/1"])
                     (add_tags . ["has space"]))
                   '((operation . "patch_tags")
                     (filter . ((unread . t))))))
      (should (equal (plist-get (loki-assistant-elfeed-test--call request) :error)
                     "invalid-request")))))

(ert-deftest loki-assistant-elfeed-test-update ()
  (loki-assistant-elfeed-test--with-db
    (loki-assistant-elfeed-test--seed)
    (let (called)
      ;; 队列忙时拒绝。
      (cl-letf (((symbol-function 'elfeed-queue-count-total) (lambda () 3)))
        (should (equal (plist-get (loki-assistant-elfeed-test--call
                                   '((operation . "update")))
                                  :error)
                       "elfeed-update-in-progress")))
      ;; 全量更新：入队后立即返回队列状态。
      (cl-letf (((symbol-function 'elfeed-queue-count-total) (lambda () 0))
                ((symbol-function 'elfeed-update) (lambda () (setq called 'all))))
        (let* ((reply (loki-assistant-elfeed-test--call '((operation . "update"))))
               (result (plist-get reply :result)))
          (should (eq called 'all))
          (should (eq (plist-get result :updating) t))
          (should (= (plist-get result :pending_feeds) 0))))
      ;; 单订阅更新与未知订阅。
      (setq called nil)
      (cl-letf (((symbol-function 'elfeed-queue-count-total) (lambda () 0))
                ((symbol-function 'elfeed-update-feed)
                 (lambda (url) (setq called url))))
        (let ((reply (loki-assistant-elfeed-test--call
                      '((operation . "update")
                        (feed_id . "https://b.example/feed")))))
          (should (equal called "https://b.example/feed"))
          (should (null (plist-get reply :error))))
        (should (equal (plist-get (loki-assistant-elfeed-test--call
                                   '((operation . "update")
                                     (feed_id . "https://unknown.example/feed")))
                                  :error)
                       "elfeed-feed-not-found"))))))

(ert-deftest loki-assistant-elfeed-test-include-summary-thumbnail ()
  (loki-assistant-elfeed-test--with-db
    (elfeed-db-add
     (list
      (loki-assistant-elfeed-test--entry
       "https://a.example/feed" "https://a.example/rich" "Rich" 100.0 '(unread)
       (concat "<p>Hello <b>world</b> &amp; friends</p>"
               "<script>evil()</script>"
               "<p><img src=\"https://img.example/a.jpg\"></p>")
       'html)
      (loki-assistant-elfeed-test--entry
       "https://a.example/feed" "https://a.example/long" "Long" 90.0 '(unread)
       (make-string 300 ?a))))
    ;; 无 include 时附加键缺席。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "list_entries") (limit . 10))))
           (entry (aref (plist-get (plist-get reply :result) :entries) 0)))
      (should-not (plist-member entry :summary))
      (should-not (plist-member entry :thumbnail)))
    ;; include summary：剥标签与 script、解实体、折空白。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "list_entries") (limit . 10)
                     (include . ["summary"]))))
           (entries (plist-get (plist-get reply :result) :entries)))
      (should (equal (plist-get (aref entries 0) :summary)
                     "Hello world & friends"))
      (should-not (plist-member (aref entries 0) :thumbnail))
      ;; 纯文本正文同样折叠并截断到 200 字符。
      (should (= (length (plist-get (aref entries 1) :summary)) 200)))
    ;; include thumbnail：取首个 http(s) 图片。
    (let* ((reply (loki-assistant-elfeed-test--call
                   '((operation . "list_entries") (limit . 10)
                     (include . ["thumbnail"]))))
           (entries (plist-get (plist-get reply :result) :entries)))
      (should (equal (plist-get (aref entries 0) :thumbnail)
                     "https://img.example/a.jpg"))
      (should (eq (plist-get (aref entries 1) :thumbnail) :null))
      (should-not (plist-member (aref entries 0) :summary)))
    ;; 非法 include 值。
    (should (equal (plist-get (loki-assistant-elfeed-test--call
                               '((operation . "list_entries") (limit . 10)
                                 (include . ["nope"])))
                              :error)
                   "invalid-request"))))

(ert-deftest loki-assistant-elfeed-test-unibyte-strings ()
  ;; 历史解析数据可能把 UTF-8 字节存成 unibyte 字符串，序列化须修复编码。
  (loki-assistant-elfeed-test--with-db
    (let ((title (encode-coding-string "远景论坛" 'utf-8)))
      (should-not (multibyte-string-p title))
      (elfeed-db-add
       (list (loki-assistant-elfeed-test--entry
              "https://a.example/feed" "https://a.example/u"
              title 100.0 '(unread) title)))
      (let* ((reply (loki-assistant-elfeed-test--call
                     '((operation . "list_entries") (limit . 10))))
             (entry (aref (plist-get (plist-get reply :result) :entries) 0)))
        (should (null (plist-get reply :error)))
        (should (equal (plist-get entry :title) "远景论坛")))
      (let* ((reply (loki-assistant-elfeed-test--call
                     '((operation . "get_entry") (id . "https://a.example/u"))))
             (entry (plist-get (plist-get reply :result) :entry)))
        (should (equal (plist-get entry :content) "远景论坛"))))))

(ert-deftest loki-assistant-elfeed-test-unknown-operation ()
  (loki-assistant-elfeed-test--with-db
    (should (equal (plist-get (loki-assistant-elfeed-test--call
                               '((operation . "nope")))
                              :error)
                   "invalid-request"))))

(ert-deftest loki-assistant-elfeed-test-open ()
  ;; 打开界面推迟到事件循环执行，入口本身立即返回 t。
  (let (opened deferred)
    (cl-letf (((symbol-function 'run-at-time)
               (lambda (_secs _repeat fn &rest _args)
                 (setq deferred fn)
                 nil))
              ((symbol-function 'elfeed) (lambda () (setq opened t)))
              ((symbol-function 'loki-assistant-elfeed--focus-frame)
               (lambda () (selected-frame))))
      (should (eq (loki-assistant-elfeed-open) t))
      (should-not opened)
      (should (functionp deferred))
      (funcall deferred)
      (should opened))))

(ert-deftest loki-assistant-elfeed-test-publish-status ()
  (loki-assistant-elfeed-test--with-db
    (unwind-protect
        ;; 未读数按当前搜索过滤器口径统计；测试条目日期久远，用空过滤器匹配全部。
        (let ((elfeed-search-filter ""))
          (loki-assistant-elfeed-test--seed)
          (cl-letf (((symbol-function 'elfeed-queue-count-total) (lambda () 0)))
            (loki-assistant-elfeed--publish-status))
          (should (eq loki-assistant-elfeed--status-published t))
          (should (= (loki-assistant-status-get-value 'elfeed 'unread_count) 3))
          (let ((update (loki-assistant-status-get-value 'elfeed 'update)))
            (should (eq (cdr (assoc 'updating update)) :false))
            (should (= (cdr (assoc 'pending_feeds update)) 0))
            (should (numberp (cdr (assoc 'last_update update))))))
      (loki-assistant-status-set-value 'elfeed 'unread_count nil)
      (loki-assistant-status-set-value 'elfeed 'update nil))))

(provide 'loki-assistant-elfeed-tests)
;;; loki-assistant-elfeed-tests.el ends here
