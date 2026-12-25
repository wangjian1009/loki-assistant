;;; loki-assistant-agent-shell.el --- agent-shell 的 macOS 扩展  -*- lexical-binding: t; -*-

;; Copyright (C) 2026 realazy

;; Author: Loki Assistant contributors
;; Based-on: https://github.com/cxa/agent-shell-macext
;; Version: 0.1.0
;; Package-Requires: ((emacs "29.1") (agent-shell "0.48.1"))

;; This package is free software; you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation; either version 3, or (at your option)
;; any later version.

;; This package is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with GNU Emacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:
;;
;; `loki-assistant-agent-shell' 为 `agent-shell' 提供跨设备会话、
;; 附件上传和通知集成，由 `loki-assistant' 统一加载。
;;

;;; Code:

(require 'agent-shell)
(require 'json)
(require 'loki-assistant-monitor)
(require 'project)
(autoload 'loki-assistant-agent-shell-stream-read "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-stream-subscribe "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-stream-resume "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-send-message "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-restart-session "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-clear-buffer "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-close-session "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-read-attachment "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-upload-attachment "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-find-upload "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-release-upload "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-respond-permission "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-respond-form "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-stream-capture-event "loki-assistant-agent-shell-stream")
(autoload 'loki-assistant-agent-shell-list-history "loki-assistant-agent-shell-history")
(autoload 'loki-assistant-agent-shell-resume-session "loki-assistant-agent-shell-history")
(require 'subr-x)

(declare-function agent-shell--dot-subdir "agent-shell")
(declare-function agent-shell-subscribe-to "agent-shell")
(declare-function agent-shell-viewport--buffer "agent-shell-viewport")
(declare-function agent-shell--config-option-set-model-id "agent-shell")
(declare-function agent-shell--get-available-models "agent-shell-config")
(declare-function agent-shell--current-model-id "agent-shell-config")
(declare-function agent-shell--current-mode-id "agent-shell-config")
(declare-function agent-shell--get-available-modes "agent-shell")
(declare-function loki-assistant-notify "loki-assistant")

(defgroup loki-assistant-agent-shell nil
  "`agent-shell' 的 Loki Assistant macOS 扩展。"
  :group 'agent-shell
  :prefix "loki-assistant-agent-shell-")

;;; 附件缓存

(defun loki-assistant-agent-shell--data-dir ()
  "返回扩展数据目录；目录不存在时创建，并遵循 `agent-shell-dot-subdir-function'。"
  (agent-shell--dot-subdir ".loki-assistant"))

(defun loki-assistant-agent-shell--available-cache-path (filename)
  "返回扩展数据目录中 FILENAME 的可用路径，重名时附加数字序号。"
  (let* ((dest-dir (loki-assistant-agent-shell--data-dir))
         (dest (expand-file-name filename dest-dir))
         (number 0))
    (while (or (file-exists-p dest) (file-symlink-p dest))
      (setq number (1+ number)
            dest (expand-file-name
                  (format "%s-%d%s" (file-name-sans-extension filename)
                          number (or (file-name-extension filename t) ""))
                  dest-dir)))
    dest))

(defun loki-assistant-agent-shell--copy-to-data-dir (file-path &optional filename)
  "将 FILE-PATH 复制到扩展数据目录并返回新路径，重名时附加数字序号。
FILENAME 非 nil 时作为目标文件名。"
  (let ((dest (loki-assistant-agent-shell--available-cache-path
               (or filename (file-name-nondirectory file-path)))))
    (copy-file file-path dest nil)
    dest))

;;; Notifications

(defcustom loki-assistant-agent-shell-notifications t
  "非 nil 时，通过 Loki Assistant services 发送 Agent 事件通知。"
  :type 'boolean
  :group 'loki-assistant-agent-shell)

(defcustom loki-assistant-agent-shell-notify-current-buffer nil
  "非 nil 时，即使当前正在查看该缓冲区也发送通知。
Emacs 未聚焦或当前显示其他缓冲区时始终发送通知；该变量可设置为缓冲区局部值。"
  :type 'boolean
  :group 'loki-assistant-agent-shell)

(defun loki-assistant-agent-shell--agent-name (buffer)
  "返回 BUFFER 中 Agent 的可读名称。"
  (buffer-name buffer))

(defun loki-assistant-agent-shell--describe-stop (stop-reason)
  "返回 STOP-REASON 的可读描述。"
  (pcase stop-reason
    ("end_turn"           "已完成")
    ("max_tokens"         "达到 token 上限")
    ("max_turn_requests"  "超过请求次数上限")
    ("refusal"            "Agent 拒绝执行")
    ("cancelled"          "已取消")
    ((pred stringp)       (format "已停止：%s" stop-reason))
    (_                    "已完成")))

(defun loki-assistant-agent-shell--notify (buffer title message)
  "通过 Loki Assistant services 发送 BUFFER、TITLE 和 MESSAGE 通知。"
  (loki-assistant-notify
   (and (buffer-live-p buffer) buffer)
   title
   :body message
   :module-id "emacs"
   :callback
   (lambda (response)
     (unless (plist-get response :ok)
       (message "agent-shell 通知失败 [%s]：%s"
                (plist-get response :error-code)
                (plist-get response :error-message))))))

(defun loki-assistant-agent-shell--current-session-buffer-p (buffer current-buffer)
  "如果 CURRENT-BUFFER 是 BUFFER 或其 viewport 缓冲区则返回非 nil。"
  (or (eq buffer current-buffer)
      (and (fboundp 'agent-shell-viewport--buffer)
           (let ((viewport-buffer
                  (agent-shell-viewport--buffer
                   :shell-buffer buffer
                   :existing-only t)))
             (eq viewport-buffer current-buffer)))))

(defun loki-assistant-agent-shell--should-notify-p (buffer)
  "判断 BUFFER 是否应发送通知。"
  (or (not (frame-focus-state))
      (not (loki-assistant-agent-shell--current-session-buffer-p
            buffer
            (window-buffer (selected-window))))
      (buffer-local-value 'loki-assistant-agent-shell-notify-current-buffer buffer)))

(defun loki-assistant-agent-shell--handle-event (buffer event)
  "处理 BUFFER 的 `agent-shell' EVENT 并发送通知。"
  (when (and loki-assistant-agent-shell-notifications
             (loki-assistant-agent-shell--should-notify-p buffer))
    (let ((data (map-elt event :data))
          (agent (loki-assistant-agent-shell--agent-name buffer)))
      (pcase (map-elt event :event)
        ('permission-request
         (loki-assistant-agent-shell--notify buffer agent "需要授权"))
        ('turn-complete
         (loki-assistant-agent-shell--notify
          buffer agent
          (loki-assistant-agent-shell--describe-stop (map-elt data :stop-reason))))))))

(defun loki-assistant-agent-shell--setup-notifications ()
  "订阅 `agent-shell' 事件并通过 Loki Assistant 发送通知。"
  (let ((buffer (current-buffer)))
    (agent-shell-subscribe-to
     :shell-buffer buffer
     :on-event (lambda (event)
                 (loki-assistant-agent-shell--handle-event buffer event)))))

;;; 执行状态

(defun loki-assistant-agent-shell--config-id (config)
  "返回 CONFIG 的 Agent 标识字符串。"
  (let ((id (map-elt config :identifier)))
    (cond ((and id (symbolp id)) (symbol-name id))
          ((and (stringp id) (not (string-blank-p id))) id))))

(defun loki-assistant-agent-shell--icon-url (name)
  "根据 Agent Shell 的图标配置 NAME 返回 HTTPS 地址。"
  (when (stringp name)
    (cond ((string-prefix-p "https://" name t) name)
          ((string-match-p "\\`[[:alnum:]_-]+\\.png\\'" name)
           (concat "https://unpkg.com/@lobehub/icons-static-png@latest/dark/" name)))))

(defun loki-assistant-agent-shell--agent-configs ()
  "返回已配置的 Agent 标识与配置的映射。"
  (let* ((configs (if (functionp agent-shell-agent-configs)
                      (funcall agent-shell-agent-configs)
                    agent-shell-agent-configs))
         (seen (make-hash-table :test 'equal))
         entries)
    (dolist (entry configs)
      (when-let* ((config (if (functionp entry) (ignore-errors (funcall entry)) entry))
                  (id (loki-assistant-agent-shell--config-id config))
                  (name (map-elt config :buffer-name))
                  ((and (stringp name) (not (string-blank-p name)) (not (gethash id seen)))))
        (puthash id t seen)
        (push (cons id config) entries)))
    (nreverse entries)))

(defun loki-assistant-agent-shell--executable-p (config)
  "判断 Emacs 能否找到 CONFIG 的启动命令。"
  (with-temp-buffer
    (setq-local agent-shell--state (agent-shell--make-state :agent-config config))
    (condition-case nil
        (when-let* ((maker (map-elt config :client-maker))
                    (client (funcall maker (current-buffer)))
                    (command (map-elt client :command))
                    ((and (stringp command) (not (string-empty-p command)))))
          (executable-find command t))
      (error nil))))

(defun loki-assistant-agent-shell-list-agents ()
  "返回已找到启动命令的 Agent，编码为 JSON 数组。"
  (json-serialize
   (vconcat
    (cl-loop for (id . config) in (loki-assistant-agent-shell--agent-configs)
             when (loki-assistant-agent-shell--executable-p config)
             collect (let ((name (substring-no-properties (map-elt config :buffer-name)))
                           (icon (loki-assistant-agent-shell--icon-url (map-elt config :icon-name))))
                       `((id . ,id) (name . ,name) ,@(when icon `((icon . ,icon)))))))))

(defun loki-assistant-agent-shell--projects ()
  "按最近使用顺序返回含有 .agent-shell 目录的本地项目。"
  (let ((seen (make-hash-table :test 'equal))
        projects)
    (dolist (root (project-known-project-roots))
      (unless (file-remote-p root)
        (condition-case nil
            (let* ((directory (file-name-as-directory (file-truename root)))
                   (marker (expand-file-name ".agent-shell" directory)))
              (when (and (not (gethash directory seen)) (file-directory-p marker))
                (puthash directory t seen)
                (push (cons (secure-hash 'sha256 directory) directory) projects)))
          (file-error nil))))
    (nreverse projects)))

(defun loki-assistant-agent-shell-list-projects ()
  "返回可开启 Agent Shell 会话的项目列表，编码为 JSON 数组。"
  (json-serialize
   (vconcat
    (mapcar (lambda (project)
              (let* ((path (directory-file-name (cdr project)))
                     (name (file-name-nondirectory path)))
                `((id . ,(car project)) (name . ,(if (string-empty-p name) path name)) (path . ,path))))
            (loki-assistant-agent-shell--projects)))))

(defun loki-assistant-agent-shell-create-session (project-id agent-id &optional history-id)
  "在 PROJECT-ID 对应项目后台启动 AGENT-ID，可恢复 HISTORY-ID。"
  (if history-id
      (loki-assistant-agent-shell-resume-session project-id agent-id history-id)
    (loki-assistant-agent-shell--start-new-session project-id agent-id)))

(defun loki-assistant-agent-shell--start-new-session (project-id agent-id)
  "在 PROJECT-ID 中后台新建 AGENT-ID 会话，返回 JSON。"
  (let* ((root (cdr (assoc project-id (loki-assistant-agent-shell--projects))))
         (config (and root (cdr (assoc agent-id (loki-assistant-agent-shell--agent-configs))))))
    (json-serialize
     (cond
      ((not root) '((kind . "project_not_found")))
      ((not config) '((kind . "agent_not_found")))
      (t
       (condition-case nil
           (let* ((default-directory root)
                  (project-current-directory-override root)
                  (buffer (agent-shell--start :config config :no-focus t :new-session t
                                              :session-strategy 'new :cwd root)))
             (if (buffer-live-p buffer)
                 `((kind . "created") (session_id . ,(buffer-name buffer)))
               '((kind . "failed"))))
         (error '((kind . "failed")))))))))

(defun loki-assistant-agent-shell--metadata-options (options id-key)
  "将 OPTIONS 转为元数据数组，使用 ID-KEY 读取选项标识。"
  (vconcat
   (cl-loop for option in (append options nil)
            for id = (map-elt option id-key)
            for name = (map-elt option :name)
            for description = (map-elt option :description)
            when (and (stringp id) (not (string-empty-p id)))
            collect `((id . ,id)
                      (name . ,(if (and (stringp name) (not (string-empty-p name))) name id))
                      ,@(when (stringp description) `((description . ,description)))))))

(defun loki-assistant-agent-shell--current-model-id (state)
  "读取 STATE 中 Agent 确认的当前模型标识。"
  (if (fboundp 'agent-shell--current-model-id)
      (agent-shell--current-model-id state)
    (map-nested-elt state '(:session :model-id))))

(defun loki-assistant-agent-shell--available-models (state)
  "读取 STATE 中 Agent 提供的模型选项。"
  (if (fboundp 'agent-shell--get-available-models)
      (agent-shell--get-available-models state)
    (map-nested-elt state '(:session :models))))

(defun loki-assistant-agent-shell--current-mode-id (state)
  "读取 STATE 中 Agent 确认的当前模式标识。"
  (if (fboundp 'agent-shell--current-mode-id)
      (agent-shell--current-mode-id state)
    (map-nested-elt state '(:session :mode-id))))

(defun loki-assistant-agent-shell--available-modes (state)
  "读取 STATE 中 Agent 提供的模式选项。"
  (if (fboundp 'agent-shell--get-available-modes)
      (agent-shell--get-available-modes state)
    (or (map-nested-elt state '(:session :modes))
        (map-nested-elt state '(:available-modes :modes)))))

(defun loki-assistant-agent-shell--current-mode (state)
  "返回 STATE 中 Agent 确认的当前模式，名称缺失时回退到标识。"
  (when-let* ((mode-id (loki-assistant-agent-shell--current-mode-id state))
              ((stringp mode-id))
              ((not (string-empty-p mode-id))))
    (let ((name (map-elt (seq-find (lambda (option) (equal (map-elt option :id) mode-id))
                                   (loki-assistant-agent-shell--available-modes state))
                         :name)))
      `((id . ,mode-id)
        (name . ,(if (and (stringp name) (not (string-empty-p name))) name mode-id))))))

(defun loki-assistant-agent-shell--metadata ()
  "读取当前已初始化会话的元数据。"
  (let* ((state agent-shell--state)
         (commands (map-elt state :available-commands))
         (models (loki-assistant-agent-shell--available-models state))
         (modes (loki-assistant-agent-shell--available-modes state))
         (model (loki-assistant-agent-shell--current-model-id state))
         (mode (loki-assistant-agent-shell--current-mode state)))
    `((kind . "ready")
      (commands . ,(vconcat
                    (cl-loop for command in (append commands nil)
                             for name = (map-elt command 'name)
                             for description = (map-elt command 'description)
                             for hint = (map-nested-elt command '(input hint))
                             when (and (stringp name) (not (string-empty-p name)))
                             collect `((name . ,name)
                                       (description . ,(if (stringp description) description ""))
                                       ,@(when (stringp hint) `((input_hint . ,hint)))))))
      (models . ,(loki-assistant-agent-shell--metadata-options models :model-id))
      (modes . ,(loki-assistant-agent-shell--metadata-options modes :id))
      ,@(when (stringp model) `((current_model_id . ,model)))
      ,@(when mode `((current_mode . ,mode))))))

(defun loki-assistant-agent-shell--session-buffer (session-id)
  "返回 SESSION-ID 对应且仍有效的 Agent Shell buffer。"
  (let ((buffer (get-buffer session-id)))
    (and buffer (memq buffer (agent-shell-buffers)) buffer)))

(defun loki-assistant-agent-shell--initialized-p ()
  "判断当前 Agent Shell 会话是否完成初始化。"
  (if (fboundp 'agent-shell-initialized-p)
      (agent-shell-initialized-p)
    (agent-shell-session-id)))

(defun loki-assistant-agent-shell-session-metadata (session-id)
  "返回 SESSION-ID 当前支持的命令、模型和模式，编码为 JSON。"
  (json-serialize
   (if-let* ((buffer (loki-assistant-agent-shell--session-buffer session-id)))
       (with-current-buffer buffer
         (if (loki-assistant-agent-shell--initialized-p)
             (loki-assistant-agent-shell--metadata)
           '((kind . "initializing"))))
     '((kind . "missing")))))

(defvar-local loki-assistant-agent-shell--model-operations nil)
(defvar-local loki-assistant-agent-shell--pending-model-operation nil)

(defun loki-assistant-agent-shell--finish-model-operation (buffer operation-id state model-id applied)
  "记录 BUFFER 中 OPERATION-ID 的模型设置结果。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (equal operation-id (car loki-assistant-agent-shell--pending-model-operation))
        (setq loki-assistant-agent-shell--pending-model-operation nil))
      (let* ((operations loki-assistant-agent-shell--model-operations)
             (result
              (cond
               ((not (eq state agent-shell--state)) '((kind . "outcome_unknown")))
               (applied
                (let ((metadata (loki-assistant-agent-shell--metadata)))
                  (if (equal model-id (alist-get 'current_model_id metadata))
                      metadata
                    '((kind . "failed")))))
               (t '((kind . "failed"))))))
        (when (and operations (gethash operation-id operations))
          (puthash operation-id result operations)
          (run-at-time 30 nil #'remhash operation-id operations))
        result))))

(defun loki-assistant-agent-shell-set-session-model (session-id model-id operation-id)
  "通过 Agent Shell 设置 SESSION-ID 的 MODEL-ID，登记 OPERATION-ID。"
  (json-serialize
   (if-let* ((buffer (loki-assistant-agent-shell--session-buffer session-id)))
       (with-current-buffer buffer
         (let ((state agent-shell--state))
           (cond
            ((not (loki-assistant-agent-shell--initialized-p)) '((kind . "initializing")))
            ((and loki-assistant-agent-shell--model-operations
                  (gethash operation-id loki-assistant-agent-shell--model-operations)))
            ((eq state (cdr loki-assistant-agent-shell--pending-model-operation))
             '((kind . "busy")))
            (t
             (let ((metadata (loki-assistant-agent-shell--metadata)))
               (cond
                ((equal model-id (alist-get 'current_model_id metadata)) metadata)
                ((not (seq-find (lambda (model) (equal model-id (alist-get 'id model)))
                                (alist-get 'models metadata)))
                 '((kind . "model_not_found")))
                ((not (eq (agent-shell-status) 'ready)) '((kind . "busy")))
                (t
                 (unless loki-assistant-agent-shell--model-operations
                   (setq loki-assistant-agent-shell--model-operations (make-hash-table :test #'equal)))
                 (let ((operations loki-assistant-agent-shell--model-operations))
                   (setq loki-assistant-agent-shell--pending-model-operation (cons operation-id state))
                   (puthash operation-id '((kind . "pending")) operations)
                   (condition-case nil
                       (agent-shell--config-option-set-model-id
                        :model-id model-id
                        :on-success (lambda ()
                                      (loki-assistant-agent-shell--finish-model-operation
                                       buffer operation-id state model-id t))
                        :on-failure (lambda (&rest _)
                                      (loki-assistant-agent-shell--finish-model-operation
                                       buffer operation-id state model-id nil)))
                     (error (loki-assistant-agent-shell--finish-model-operation
                             buffer operation-id state model-id nil)))
                   (gethash operation-id operations)))))))))
     '((kind . "missing")))))

(defun loki-assistant-agent-shell-session-model-result (session-id operation-id)
  "查询 SESSION-ID 中 OPERATION-ID 对应的模型设置结果。"
  (json-serialize
   (if-let* ((buffer (loki-assistant-agent-shell--session-buffer session-id)))
       (with-current-buffer buffer
         (or (and loki-assistant-agent-shell--model-operations
                  (gethash operation-id loki-assistant-agent-shell--model-operations))
             '((kind . "outcome_unknown"))))
     '((kind . "outcome_unknown")))))

(defun loki-assistant-agent-shell--finish-mode-operation (buffer operation-id state mode-id applied)
  "记录 BUFFER 中 OPERATION-ID 的模式设置结果。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (equal operation-id (car loki-assistant-agent-shell--pending-mode-operation))
        (setq loki-assistant-agent-shell--pending-mode-operation nil))
      (let* ((operations loki-assistant-agent-shell--model-operations)
             (result
              (cond
               ((not (eq state agent-shell--state)) '((kind . "outcome_unknown")))
               (applied
                (loki-assistant-agent-shell--metadata))
               (t '((kind . "failed"))))))
        (when (and operations (gethash operation-id operations))
          (puthash operation-id result operations)
          (run-at-time 30 nil #'remhash operation-id operations))
        result))))

(defvar-local loki-assistant-agent-shell--pending-mode-operation nil)

(defun loki-assistant-agent-shell-set-session-mode (session-id mode-id operation-id)
  "通过 Agent Shell 设置 SESSION-ID 的 MODE-ID，登记 OPERATION-ID。"
  (json-serialize
   (if-let* ((buffer (loki-assistant-agent-shell--session-buffer session-id)))
       (with-current-buffer buffer
         (let ((state agent-shell--state))
           (cond
            ((not (loki-assistant-agent-shell--initialized-p)) '((kind . "initializing")))
            ((and loki-assistant-agent-shell--model-operations
                  (gethash operation-id loki-assistant-agent-shell--model-operations)))
            ((eq state (cdr loki-assistant-agent-shell--pending-mode-operation))
             '((kind . "busy")))
            (t
             (let ((metadata (loki-assistant-agent-shell--metadata)))
               (cond
                ((equal mode-id (alist-get 'id (alist-get 'current_mode metadata))) metadata)
                ((not (seq-find (lambda (mode) (equal mode-id (alist-get 'id mode)))
                                (alist-get 'modes metadata)))
                 '((kind . "mode_not_found")))
                ((not (fboundp 'agent-shell--config-option-set-mode-id))
                 '((kind . "mode_not_found")))
                (t
                 (unless loki-assistant-agent-shell--model-operations
                   (setq loki-assistant-agent-shell--model-operations (make-hash-table :test #'equal)))
                 (let ((operations loki-assistant-agent-shell--model-operations))
                   (setq loki-assistant-agent-shell--pending-mode-operation (cons operation-id state))
                   (puthash operation-id '((kind . "pending")) operations)
                   (condition-case nil
                       (agent-shell--config-option-set-mode-id
                        :mode-id mode-id
                        :on-success (lambda ()
                                      (loki-assistant-agent-shell--finish-mode-operation
                                       buffer operation-id state mode-id t))
                        :on-failure (lambda (&rest _)
                                      (loki-assistant-agent-shell--finish-mode-operation
                                       buffer operation-id state mode-id nil)))
                     (error (loki-assistant-agent-shell--finish-mode-operation
                             buffer operation-id state mode-id nil)))
                   (gethash operation-id operations)))))))))
     '((kind . "missing")))))

(defun loki-assistant-agent-shell-session-mode-result (session-id operation-id)
  "查询 SESSION-ID 中 OPERATION-ID 对应的模式设置结果。"
  (json-serialize
   (if-let* ((buffer (loki-assistant-agent-shell--session-buffer session-id)))
       (with-current-buffer buffer
         (or (and loki-assistant-agent-shell--model-operations
                  (gethash operation-id loki-assistant-agent-shell--model-operations))
             '((kind . "outcome_unknown"))))
     '((kind . "outcome_unknown")))))

(defvar-local loki-assistant-agent-shell--status-subscription nil)
(defvar-local loki-assistant-agent-shell--outcome nil)

(defun loki-assistant-agent-shell--collect-status (write)
  "用 WRITE 发布当前各会话的执行状态快照。"
  (let (entries)
    (dolist (buffer (agent-shell-buffers))
      (with-current-buffer buffer
        (when (and agent-shell--state
                   (not (eq agent-shell-session-strategy 'loki-assistant-agent-shell--history-strategy)))
          (loki-assistant-agent-shell--subscribe-status)
          (push (loki-assistant-agent-shell--status-entry) entries))))
    (funcall write "emacs" "agent_shell"
             (vconcat (sort entries (lambda (left right)
                                      (string< (alist-get 'id left) (alist-get 'id right))))))))

(defun loki-assistant-agent-shell--status-title ()
  "返回当前会话用于显示的标题首行。"
  (when-let* ((title (map-nested-elt agent-shell--state '(:session :title)))
              ((stringp title))
              (first-line (car (split-string (string-trim title) "[\r\n]+" t)))
              (line (string-trim (substring-no-properties first-line)))
              ((not (string-empty-p line))))
    (if (> (length line) 96)
        (concat (substring line 0 95) "…")
      line)))

(defun loki-assistant-agent-shell--status-entry ()
  "读取当前会话的 Agent、标题、模型、模式、执行阶段和回合结果。"
  (let* ((client (map-elt agent-shell--state :client))
         (live (and (process-live-p (get-buffer-process (current-buffer)))
                    (or (not client) (process-live-p (map-elt client :process)))))
         (status (and live (agent-shell-status)))
         (phase (cond
                 ((not live) "disconnected")
                 ((eq status 'blocked) "waiting_input")
                 ((and (not loki-assistant-agent-shell--outcome)
                       (not (if (fboundp 'agent-shell-initialized-p)
                                (agent-shell-initialized-p)
                              (agent-shell-session-id))))
                  "starting")
                 ((eq status 'busy) "running")
                 (loki-assistant-agent-shell--outcome
                  (car loki-assistant-agent-shell--outcome))
                 (t "idle")))
         (reason (and (equal phase (car loki-assistant-agent-shell--outcome))
                      (cdr loki-assistant-agent-shell--outcome)))
         (title (loki-assistant-agent-shell--status-title))
         (model (loki-assistant-agent-shell--current-model-id agent-shell--state))
         (model-name (when (and (stringp model) (not (string-empty-p model)))
                       (map-elt
                        (seq-find (lambda (option) (equal (map-elt option :model-id) model))
                                  (loki-assistant-agent-shell--available-models agent-shell--state))
                        :name)))
         (mode (loki-assistant-agent-shell--current-mode agent-shell--state))
         (agent-id (loki-assistant-agent-shell--config-id (map-elt agent-shell--state :agent-config))))
    `((id . ,(buffer-name))
      (phase . ,phase)
      ,@(when agent-id `((agent_id . ,agent-id)))
      ,@(when title `((title . ,title)))
      ,@(when (and (stringp model) (not (string-empty-p model))) `((current_model_id . ,model)))
      ,@(when (and (stringp model-name) (not (string-empty-p model-name)))
          `((current_model_name . ,model-name)))
      ,@(when mode `((current_mode . ,mode)))
      ,@(when reason `((stop_reason . ,reason))))))

(defun loki-assistant-agent-shell--status-event (buffer event)
  "记录 BUFFER 的 EVENT 结果并请求同步状态。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (memq (map-elt event :event) '(input-submitted turn-complete session-restored))
        (loki-assistant-agent-shell-stream-capture-event (map-elt event :event)))
      (pcase (map-elt event :event)
        ((or 'init-started 'session-selected 'input-submitted)
         (setq loki-assistant-agent-shell--outcome nil)
         (loki-assistant-status-trigger-sync t))
        ('turn-complete
         (let* ((stop (map-nested-elt event '(:data :stop-reason)))
                (reason (if (member stop '("end_turn" "cancelled" "max_tokens" "max_turn_requests" "refusal"))
                            stop "other"))
                (phase (pcase reason
                         ("end_turn" "completed")
                         ("cancelled" "cancelled")
                         (_ "failed"))))
           (setq loki-assistant-agent-shell--outcome (cons phase reason))
           (loki-assistant-status-trigger-sync t)))
        ('error
         (setq loki-assistant-agent-shell--outcome '("failed" . "other"))
         (loki-assistant-status-trigger-sync t))
        ((or 'init-finished 'prompt-ready 'permission-request 'permission-response
             'elicitation-request 'elicitation-response 'clean-up)
         (loki-assistant-status-trigger-sync t))
        ((or 'session-title-changed 'config-option-update)
         (loki-assistant-status-trigger-sync))))))

(defun loki-assistant-agent-shell--subscribe-status ()
  "订阅当前 Agent Shell buffer 的执行事件。"
  (require 'loki-assistant-agent-shell-stream)
  (unless loki-assistant-agent-shell--status-subscription
    (let ((buffer (current-buffer)))
      (setq loki-assistant-agent-shell--status-subscription
            (agent-shell-subscribe-to
             :shell-buffer buffer
             :on-event (lambda (event)
                         (loki-assistant-agent-shell--status-event buffer event)))))))

;;; Setup

(cl-defun loki-assistant-agent-shell--sync-model-change (set-model &rest arguments &key on-success &allow-other-keys)
  "在 SET-MODEL 确认成功时同步状态，再调用 ON-SUCCESS。"
  (apply set-model
         (plist-put arguments :on-success
                    (lambda ()
                      (loki-assistant-status-trigger-sync)
                      (when on-success (funcall on-success))))))

(advice-add 'agent-shell--config-option-set-model-id :around
            #'loki-assistant-agent-shell--sync-model-change)

(cl-defun loki-assistant-agent-shell--sync-mode-change (set-mode &rest arguments &key on-success &allow-other-keys)
  "在 SET-MODE 确认成功时同步状态，再调用 ON-SUCCESS。"
  (apply set-mode
         (plist-put arguments :on-success
                    (lambda ()
                      (loki-assistant-status-trigger-sync)
                      (when on-success (funcall on-success))))))

(advice-add 'agent-shell--config-option-set-mode-id :around
            #'loki-assistant-agent-shell--sync-mode-change)

;;;###autoload
(defun loki-assistant-agent-shell-setup ()
  "为 `agent-shell' 设置 Loki Assistant 的 macOS 扩展。
由 `loki-assistant' 在 `agent-shell' 加载后加入 mode hook。"
  (unless (eq system-type 'darwin)
    (user-error "loki-assistant-agent-shell 仅支持 macOS"))
  (loki-assistant-agent-shell--setup-notifications)
  (when (and (derived-mode-p 'agent-shell-mode) agent-shell--state)
    (loki-assistant-agent-shell--subscribe-status)
    (loki-assistant-status-trigger-sync)))

(dolist (buffer (when (fboundp 'agent-shell-buffers) (agent-shell-buffers)))
  (with-current-buffer buffer
    (when agent-shell--state
      (loki-assistant-agent-shell--subscribe-status))))

(provide 'loki-assistant-agent-shell)

;;; loki-assistant-agent-shell.el ends here
