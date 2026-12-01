;;; loki-assistant-mail.el --- 邮件服务的 Emacs 入口 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'subr-x)

(declare-function loki-assistant-request "loki-assistant")
(declare-function mu4e "mu4e")
(declare-function mu4e--init-handlers "mu4e")
(declare-function mu4e--start "mu4e")
(declare-function mu4e--server-find "mu4e-server")
(declare-function mu4e--server-move "mu4e-server")
(declare-function mu4e--server-plist-get "mu4e-server")
(declare-function mu4e--server-queries "mu4e-server")
(declare-function mu4e--server-view "mu4e-server")
(declare-function mu4e-bookmarks "mu4e-bookmarks")
(declare-function mu4e-compose-mail "mu4e-compose")
(declare-function mu4e-database-path "mu4e-server")
(declare-function mu4e-get-headers-buffer "mu4e-window")
(declare-function mu4e-get-refile-folder "mu4e-folders")
(declare-function mu4e-get-trash-folder "mu4e-folders")
(declare-function mu4e-headers-mode "mu4e-headers")
(declare-function mu4e-running-p "mu4e-server")
(declare-function mu4e-search-bookmark "mu4e-search")
(declare-function mu4e-update-index-nonlazy "mu4e-update")
(declare-function message-goto-body "message")
(declare-function mml-quote-region "mml")
(defvar mu4e--started)
(defvar mu4e--server-indexing)
(defvar mu4e--server-process)
(defvar mu4e-error-func)
(defvar mu4e-hide-index-messages)
(defvar mu4e-index-update-status)
(defvar mu4e-info-func)
(defvar mu4e-query-rewrite-function)
(defvar mu4e-remove-func)
(defvar mu4e-search-full)
(defvar mu4e-search-hide-enabled)
(defvar mu4e-search-hide-predicate)
(defvar mu4e-search-include-related)
(defvar mu4e-search-results-limit)
(defvar mu4e-search-skip-duplicates)
(defvar mu4e-search-sort-direction)
(defvar mu4e-search-sort-field)
(defvar mu4e-search-threads)
(defvar mu4e-trash-without-flag)
(defvar mu4e-update-func)
(defvar mu4e-view-auto-mark-as-read)
(defvar mu4e-view-func)

(defcustom loki-assistant-mail-inbox-bookmark-key ?i
  "托盘打开收件箱时使用的 mu4e 书签快捷键。"
  :type 'character
  :group 'loki-assistant)

(cl-defstruct loki-assistant-mail--index-job
  id process deadline timer started last-counts)

(cl-defstruct loki-assistant-mail--unread-job
  process start end active done found error messages)

(defvar loki-assistant-mail--index-job nil
  "当前由 services 委托给 Emacs 的索引任务。")

(defvar loki-assistant-mail--unread-job nil
  "当前在 mu4e 后台查询未读邮件的任务。")

(defvar loki-assistant-mail--refresh-timer nil
  "合并连续邮件变更回执的定时器。")

(defun loki-assistant-mail--database (&optional index-info)
  "返回当前 mu4e 的数据库位置和 mu 可执行文件。
INDEX-INFO 非空时附带索引计数。"
  (let ((database (mu4e-database-path)))
    `((program . ,(car (process-command mu4e--server-process)))
      (home . ,(directory-file-name (file-name-directory database)))
      ,@(when (and (natnump (plist-get index-info :checked))
                   (natnump (plist-get index-info :updated)))
          `((index . ,(loki-assistant-mail--index-counts index-info)))))))

(defun loki-assistant-mail--mu4e-running-p ()
  "判断当前 Emacs 是否持有正在运行的 mu 进程。"
  (and (fboundp 'mu4e-running-p) (mu4e-running-p)))

(defun loki-assistant-mail--ensure-mu4e ()
  "按需加载 mu4e，在后台启动并检查 mu 进程。"
  (let ((command (symbol-function 'mu4e)))
    ;; 加载时用户的配置也可能启动 mu4e，先执行配置再检查进程。
    (when (autoloadp command)
      (autoload-do-load command 'mu4e))
    (unless (loki-assistant-mail--mu4e-running-p)
      (when (or (fboundp 'mu4e) (require 'mu4e nil t))
        (mu4e t)))
    (loki-assistant-mail--mu4e-running-p)))

(defun loki-assistant-mail--inbox-query ()
  "解析用于打开收件箱和发布未读列表的 mu4e 书签查询。"
  (let* ((key loki-assistant-mail-inbox-bookmark-key)
         (bookmark (seq-find (lambda (item) (eql (plist-get item :key) key))
                             (mu4e-bookmarks)))
         (query (plist-get bookmark :query))
         (query (if (functionp query) (funcall query) query)))
    (unless (and (stringp query) (not (string-blank-p query)))
      (user-error "mu4e 未配置快捷键 %s 对应的收件箱书签" (key-description (vector key))))
    query))

(defun loki-assistant-mail--consume-unread-reply (job reply)
  "处理 mu4e 返回给 JOB 的 REPLY，返回非空表示已消费。"
  (let ((marker (plist-get (car (plist-get reply :queries)) :query)))
    (cond
     ((equal marker (loki-assistant-mail--unread-job-start job))
      (setf (loki-assistant-mail--unread-job-active job) t))
     ((equal marker (loki-assistant-mail--unread-job-end job))
      (setf (loki-assistant-mail--unread-job-done job) t)
      (setq loki-assistant-mail--unread-job nil)
      t)
     ((loki-assistant-mail--unread-job-active job)
      (cond
       ((plist-member reply :erase) t)
       ((plist-member reply :headers)
        (condition-case err
            (dolist (header (mu4e--server-plist-get reply :headers))
              (push header (loki-assistant-mail--unread-job-messages job)))
          (error (setf (loki-assistant-mail--unread-job-error job) (error-message-string err))))
        t)
       ((plist-member reply :found)
        (setf (loki-assistant-mail--unread-job-found job) t))
       ((plist-member reply :error)
        (setf (loki-assistant-mail--unread-job-error job)
              (or (plist-get reply :message) "mu4e 未读查询失败"))))))))

(defun loki-assistant-mail--read-mu4e-reply (read-reply)
  "从 READ-REPLY 取出下一条交给 mu4e 界面的回执。"
  (let ((reply (funcall read-reply)))
    (while (and reply loki-assistant-mail--unread-job
                (eq mu4e--server-process
                    (loki-assistant-mail--unread-job-process loki-assistant-mail--unread-job))
                (loki-assistant-mail--consume-unread-reply loki-assistant-mail--unread-job reply))
      (setq reply (funcall read-reply)))
    reply))

(defun loki-assistant-mail--unread-headers (headers)
  "从收件箱 HEADERS 提取 mu4e 中可见的未读邮件，按日期倒序排列。"
  (let* ((hide (and mu4e-search-hide-enabled mu4e-search-hide-predicate))
         (unread
          (seq-filter (lambda (header)
                        (let ((flags (plist-get header :flags)))
                          ;; 与 mu4e-headers-next-unread 使用同样的未读条件。
                          (and (memq 'unread flags) (not (memq 'trashed flags))
                               (not (and hide (funcall hide header))))))
                      headers))
         (newest-first (sort unread (lambda (left right)
                                      (time-less-p (or (plist-get right :date) 0)
                                                   (or (plist-get left :date) 0))))))
    (mapcar (lambda (header)
              `((message_id . ,(plist-get header :message-id))
                (subject . ,(or (plist-get header :subject) :null))))
            newest-first)))

(defun loki-assistant-mail-unread-for-refresh ()
  "按打开收件箱时的 mu4e 搜索设置查询可见的未读邮件，返回 JSON 文本。"
  (cond
   ((not (loki-assistant-mail--ensure-mu4e)) 'unavailable)
   ((or mu4e--server-indexing
        (and loki-assistant-mail--unread-job
             (eq mu4e--server-process
                 (loki-assistant-mail--unread-job-process loki-assistant-mail--unread-job))))
    'busy)
   (t
    (let* ((query (replace-regexp-in-string "[[:cntrl:]]" " " (loki-assistant-mail--inbox-query)))
           (query (if mu4e-query-rewrite-function (funcall mu4e-query-rewrite-function query) query))
           (process mu4e--server-process)
           (marker (format "msgid:loki-assistant-unread-%s" (float-time)))
           (start (concat marker "-start"))
           (end (concat marker "-end"))
           (job (make-loki-assistant-mail--unread-job :process process :start start :end end))
           (deadline (+ 5 (float-time))))
      (unless (and (stringp query) (not (string-blank-p query)))
        (user-error "mu4e 收件箱书签改写后的查询为空"))
      (setq loki-assistant-mail--unread-job job)
      ;; mu server 按接收顺序执行命令。界面只接收这两个标记之外的查询回执。
      (condition-case err
          (progn
            (mu4e--server-queries (list start))
            (mu4e--server-find query mu4e-search-threads mu4e-search-sort-field
                               mu4e-search-sort-direction
                               (unless mu4e-search-full mu4e-search-results-limit)
                               mu4e-search-skip-duplicates mu4e-search-include-related)
            (mu4e--server-queries (list end)))
        (error
         (setq loki-assistant-mail--unread-job nil)
         (signal (car err) (cdr err))))
      (while (and (not (loki-assistant-mail--unread-job-done job))
                  (process-live-p process) (< (float-time) deadline))
        (accept-process-output process (max 0 (- deadline (float-time)))))
      (cond
       ((loki-assistant-mail--unread-job-error job)
        (error "mu4e 未读查询失败：%s" (loki-assistant-mail--unread-job-error job)))
       ((not (process-live-p process)) 'unavailable)
       ((not (loki-assistant-mail--unread-job-done job)) 'busy)
       ((not (loki-assistant-mail--unread-job-found job))
        (error "mu4e 未返回未读查询结果"))
       (t (decode-coding-string
           (json-serialize
            `((messages . ,(vconcat (loki-assistant-mail--unread-headers
                                     (nreverse (loki-assistant-mail--unread-job-messages job)))))))
           'utf-8)))))))

(defun loki-assistant-mail--index-counts (info)
  "将 mu 索引回执 INFO 中的计数转为 JSON 对象可用的 alist。"
  `((checked . ,(plist-get info :checked))
    (updated . ,(plist-get info :updated))
    ,@(let ((removed (plist-get info :cleaned-up)))
        (when (natnump removed)
          `((cleaned_up . ,removed))))))

(defun loki-assistant-mail--report-index (job result)
  "将 JOB 的索引进度或最终 RESULT 异步回报给 services。"
  (require 'loki-assistant)
  (loki-assistant-request
   "POST" (format "/mail/index/result/%s" (loki-assistant-mail--index-job-id job))
   :body result :timeout 5
   :callback
   (lambda (response)
     (unless (or (plist-get response :ok)
                 (equal (plist-get response :error-code) "mail-index-request-not-found"))
       (message "邮件索引回报失败：%s" (plist-get response :error-message))))))

(defun loki-assistant-mail--report-index-progress (job info)
  "从 INFO 取出已变化的计数并回报给 JOB。"
  (when (and (natnump (plist-get info :checked))
             (natnump (plist-get info :updated)))
    (let ((counts (loki-assistant-mail--index-counts info)))
      (unless (equal counts (loki-assistant-mail--index-job-last-counts job))
        (setf (loki-assistant-mail--index-job-last-counts job) counts)
        (loki-assistant-mail--report-index job `((status . "running") (index . ,counts)))))))

(defun loki-assistant-mail--finish-index (job result)
  "结束 JOB，并将最终 RESULT 异步回报给 services。"
  (when (eq job loki-assistant-mail--index-job)
    (when-let* ((timer (loki-assistant-mail--index-job-timer job)))
      (cancel-timer timer))
    (setq loki-assistant-mail--index-job nil)
    (loki-assistant-mail--report-index job result)))

(defun loki-assistant-mail--fail-index (job reason)
  "结束 JOB，并回报失败原因 REASON。"
  (loki-assistant-mail--finish-index job `((status . "failed") (error . ,reason))))

(defun loki-assistant-mail--handle-index-reply (handler info)
  "静默处理 services 索引的 INFO，并回报当前计数或最终结果。"
  (let ((job loki-assistant-mail--index-job))
    (if (and job (loki-assistant-mail--index-job-started job)
             (eq (loki-assistant-mail--index-job-process job) mu4e--server-process)
             (eq (plist-get info :info) 'index))
        (let ((mu4e-hide-index-messages t))
          (unwind-protect
              (funcall handler info)
            (pcase (plist-get info :status)
              ('running
               (loki-assistant-mail--report-index-progress job info))
              ('complete
               (condition-case err
                   (loki-assistant-mail--finish-index
                    job `((status . "completed")
                          (database . ,(loki-assistant-mail--database info))))
                 (error (loki-assistant-mail--fail-index job (error-message-string err))))))))
      (funcall handler info))))

(defun loki-assistant-mail--advance-index (job)
  "在 mu4e 空闲时发起 JOB，同时监控超时与进程退出。"
  (when (eq job loki-assistant-mail--index-job)
    (cond
     ((not (and (loki-assistant-mail--mu4e-running-p)
                (eq (loki-assistant-mail--index-job-process job) mu4e--server-process)))
      (loki-assistant-mail--fail-index job "mu4e 进程已退出，无法确认索引结果。"))
     ((>= (float-time) (loki-assistant-mail--index-job-deadline job))
      (loki-assistant-mail--fail-index job "等待 mu4e 索引完成超时。"))
     ((and (not (loki-assistant-mail--index-job-started job))
           (not mu4e--server-indexing))
      (setf (loki-assistant-mail--index-job-started job) t)
      (condition-case err
          (let ((mu4e-hide-index-messages t))
            (mu4e-update-index-nonlazy))
        (error (loki-assistant-mail--fail-index job (error-message-string err))))))))

(defun loki-assistant-mail--request-refresh ()
  "异步通知 services 刷新本机邮件状态。"
  (setq loki-assistant-mail--refresh-timer nil)
  (require 'loki-assistant)
  (loki-assistant-request
   "POST" "/mail/status/refresh"
   :callback (lambda (response)
               (unless (plist-get response :ok)
                 (message "请求刷新邮件状态失败：%s"
                          (plist-get response :error-message))))))

(defun loki-assistant-mail--schedule-refresh (&rest _)
  "将 mu4e 的成功回执合并为一次邮件状态刷新。"
  (unless loki-assistant-mail--refresh-timer
    (setq loki-assistant-mail--refresh-timer
          (run-at-time 0.2 nil #'loki-assistant-mail--request-refresh))))

(defun loki-assistant-mail--index-updated ()
  "在 mu4e 索引有变更时请求刷新邮件状态。"
  (when (> (+ (plist-get mu4e-index-update-status :updated)
              (plist-get mu4e-index-update-status :cleaned-up))
           0)
    (loki-assistant-mail--schedule-refresh)))

(defun loki-assistant-mail--observe-replies ()
  "在 mu4e 的邮件操作回执处理完成后安排刷新。"
  (when (default-value 'mu4e-info-func)
    (add-function :around (default-value 'mu4e-info-func)
                  #'loki-assistant-mail--handle-index-reply))
  ;; 打开邮件的回执也可能包含打开时自动标记已读的结果。
  (dolist (handler '(mu4e-update-func mu4e-remove-func mu4e-view-func))
    (when (default-value handler)
      (add-function :after (default-value handler)
                    #'loki-assistant-mail--schedule-refresh))))

(with-eval-after-load 'mu4e
  (advice-add 'mu4e--init-handlers :after #'loki-assistant-mail--observe-replies)
  (advice-add 'mu4e--server-eat-sexp-from-buf :around #'loki-assistant-mail--read-mu4e-reply)
  (advice-add 'mu4e--pong-handler :after #'loki-assistant-mail--schedule-refresh)
  (loki-assistant-mail--observe-replies)
  (add-hook 'mu4e-index-updated-hook #'loki-assistant-mail--index-updated))

(defun loki-assistant-mail-start-index (request-id timeout)
  "接受 services 的 REQUEST-ID，在 TIMEOUT 秒内等待、索引并回报结果。"
  (cond
   ((not (loki-assistant-mail--ensure-mu4e)) 'unavailable)
   (loki-assistant-mail--index-job (error "Emacs 已接收一轮邮件索引请求"))
   (t
    (let ((job (make-loki-assistant-mail--index-job
                :id request-id :process mu4e--server-process
                :deadline (+ (float-time) timeout))))
      (setq loki-assistant-mail--index-job job)
      (setf (loki-assistant-mail--index-job-timer job)
            (run-at-time 0 0.25 #'loki-assistant-mail--advance-index job))
      'accepted))))

(defun loki-assistant-mail--focus ()
  "选中可用于显示邮件的图形 frame。"
  (let ((frame (or (and (display-graphic-p) (selected-frame))
                   (seq-find #'display-graphic-p (frame-list))
                   (make-frame '((window-system . ns))))))
    (select-frame frame)
    (make-frame-visible frame)
    (select-frame-set-input-focus frame)
    frame))

(defun loki-assistant-mail--compose (payload)
  "使用 PAYLOAD 打开 mu4e 草稿。"
  (let* ((cc (alist-get 'cc payload))
         (bcc (alist-get 'bcc payload))
         (body (alist-get 'body payload))
         (headers (delq nil (list (and cc (cons "Cc" cc))
                                  (and bcc (cons "Bcc" bcc)))))
         (buffer (mu4e-compose-mail (alist-get 'to payload)
                                    (alist-get 'subject payload)
                                    headers)))
    (when body
      (require 'mml)
      (with-current-buffer buffer
        (save-excursion
          (message-goto-body)
          (let ((start (point)))
            (insert body "\n")
            (mml-quote-region start (point))))))))

(defun loki-assistant-mail--open-inbox ()
  "用 mu4e 当前配置打开收件箱书签。"
  (mu4e-search-bookmark (loki-assistant-mail--inbox-query)))

(defun loki-assistant-mail--open (operation &rest args)
  "启动 mu4e 后在图形 frame 中以 ARGS 执行 OPERATION。"
  (unless (require 'mu4e nil t)
    (user-error "未安装 mu4e"))
  (let* ((frame (loki-assistant-mail--focus))
         (open (lambda ()
                 (condition-case err
                     (when (frame-live-p frame)
                       (with-selected-frame frame
                         (apply operation args)))
                   (error (message "邮件操作失败：%s" (error-message-string err)))))))
    (if (and (mu4e-running-p) mu4e--started)
        (funcall open)
      (mu4e--init-handlers)
      (mu4e--start open))))

(defun loki-assistant-mail--view-message (message-id)
  "在 mu4e 中显示 MESSAGE-ID 对应的邮件。"
  ;; 首次打开正文时，mu4e 需要关联的邮件列表缓冲区。
  (with-current-buffer (mu4e-get-headers-buffer nil t)
    (unless (derived-mode-p 'mu4e-headers-mode)
      (mu4e-headers-mode)))
  (mu4e--server-view message-id (eq mu4e-view-auto-mark-as-read t)))

(defun loki-assistant-mail-open-message (message-id)
  "按 MESSAGE-ID 打开 mu4e 中的邮件。"
  (interactive (list (read-string "邮件 Message-ID：")))
  (unless (and (stringp message-id)
               (not (string-blank-p message-id))
               (not (string-match-p "[[:cntrl:]]" message-id)))
    (user-error "需要提供有效的 Message-ID"))
  (loki-assistant-mail--open #'loki-assistant-mail--view-message message-id))

(defun loki-assistant-mail-open-inbox ()
  "打开 mu4e 中配置的收件箱书签。"
  (interactive)
  (loki-assistant-mail--open #'loki-assistant-mail--open-inbox))

(define-error 'loki-assistant-mail-not-found "找不到这封邮件")
(define-error 'loki-assistant-mail-unavailable "mu4e 当前未运行或正在索引")
(define-error 'loki-assistant-mail-timeout "等待 mu4e 回执超时")

(defun loki-assistant-mail--await-message (message-id docid command deadline)
  "执行 COMMAND，等待 MESSAGE-ID 的查看回执或 DOCID 的更新回执。"
  (let* ((process mu4e--server-process)
         (on-view mu4e-view-func)
         (on-update mu4e-update-func)
         result failure
         (mu4e-view-func
          (lambda (message)
            (if (and (not docid) (equal message-id (plist-get message :message-id)))
                (setq result message)
              (funcall on-view message))))
         (mu4e-update-func
          (lambda (message moved maybe-view)
            (when (and docid (equal docid (plist-get message :docid)))
              (setq result message))
            (funcall on-update message moved maybe-view)))
         (mu4e-error-func (lambda (code message) (setq failure (cons code message)))))
    (funcall command)
    (while (and (not (or result failure)) (process-live-p process) (< (float-time) deadline))
      (accept-process-output process (max 0 (- deadline (float-time)))))
    (cond
     (result result)
     ((and (not docid) (eq (car failure) 117)) (signal 'loki-assistant-mail-not-found nil))
     (failure (error "mu4e 操作失败：%s" (cdr failure)))
     ((not (process-live-p process)) (signal 'loki-assistant-mail-unavailable nil))
     (t (signal 'loki-assistant-mail-timeout nil)))))

(defun loki-assistant-mail--remote-message (action message-id)
  "读取或操作 MESSAGE-ID 对应的邮件，返回 JSON 编码的回执。"
  (let ((result
         (condition-case err
             (progn
               (unless (and (loki-assistant-mail--mu4e-running-p) (not mu4e--server-indexing))
                 (signal 'loki-assistant-mail-unavailable nil))
               (let* ((deadline (+ (float-time) 6))
                      (message (loki-assistant-mail--await-message
                                message-id nil (lambda () (mu4e--server-view message-id nil)) deadline)))
                 (if (equal action "detail")
                     `((status . "ok") (path . ,(plist-get message :path)))
                   (let* ((docid (plist-get message :docid))
                          (folder (pcase action
                                    ("archive" (mu4e-get-refile-folder message))
                                    ("trash" (mu4e-get-trash-folder message))))
                          ;; 标记和移动使用与 mu4e-marks 对应动作相同的标志。
                          (flags (pcase action
                                   ("read" "+S-u-N")
                                   ("archive" "-N")
                                   ("trash" (if mu4e-trash-without-flag "-N" "+T-N")))))
                     (unless (integerp docid) (error "无法获取邮件的 mu4e docid"))
                     (when (> (float-time) deadline) (signal 'loki-assistant-mail-timeout nil))
                     (loki-assistant-mail--await-message
                      message-id docid (lambda () (mu4e--server-move docid folder flags t)) deadline)
                     (loki-assistant-mail--schedule-refresh)
                     '((status . "ok"))))))
           (loki-assistant-mail-not-found '((status . "not-found")))
           (loki-assistant-mail-unavailable '((status . "unavailable")))
           (loki-assistant-mail-timeout '((status . "timeout")))
           (error `((status . "failed") (error . ,(error-message-string err)))))))
    (decode-coding-string (json-serialize result) 'utf-8)))

(defun loki-assistant-mail-dispatch (action encoded-payload)
  "从 services 执行邮件 ACTION，ENCODED-PAYLOAD 为 Base64 JSON。"
  (let ((payload (json-parse-string
                  (decode-coding-string (base64-decode-string encoded-payload) 'utf-8)
                  :object-type 'alist)))
    (pcase action
      ((or "detail" "read" "archive" "trash")
       (loki-assistant-mail--remote-message action payload))
      ("config"
       (loki-assistant-mail--focus)
       (find-file payload)
       t)
      ((or "view" "inbox" "compose")
       (when (require 'mu4e nil t)
         ;; 账户选择可等待用户输入，先结束 emacsclient 的本次求值。
         (pcase action
           ("view" (run-at-time 0 nil #'loki-assistant-mail-open-message payload))
           ("inbox" (run-at-time 0 nil #'loki-assistant-mail-open-inbox))
           ("compose" (run-at-time 0 nil #'loki-assistant-mail--open
                                  #'loki-assistant-mail--compose payload)))
         t))
      (_ (error "未知的邮件操作")))))

(provide 'loki-assistant-mail)
;;; loki-assistant-mail.el ends here
