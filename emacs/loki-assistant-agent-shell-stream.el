;;; loki-assistant-agent-shell-stream.el --- Agent Shell 会话同步 -*- lexical-binding: t; -*-

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'map)
(require 'subr-x)
(require 'url-parse)
(require 'url-util)

(declare-function agent-shell-buffers "agent-shell")
(declare-function agent-shell-busy-submit-steer "agent-shell-prompt-queue")
(declare-function agent-shell-clear-buffer "agent-shell")
(declare-function agent-shell-initialized-p "agent-shell")
(declare-function agent-shell-insert "agent-shell")
(declare-function agent-shell-interrupt "agent-shell")
(declare-function agent-shell-restart "agent-shell")
(declare-function agent-shell-session-id "agent-shell")
(declare-function agent-shell-status "agent-shell")
(declare-function agent-shell-subscribe-to "agent-shell")
(declare-function agent-shell-unsubscribe "agent-shell")
(declare-function agent-shell--live-prompt-start "agent-shell-prompt")
(declare-function agent-shell--active-requests-p "agent-shell")
(declare-function agent-shell--current-shell "agent-shell")
(declare-function agent-shell--display-buffer "agent-shell")
(declare-function agent-shell--get-files-context "agent-shell")
(declare-function agent-shell--parse-file-mentions "agent-shell")
(declare-function agent-shell--permission-title "agent-shell")
(declare-function agent-shell-elicitation--field "agent-shell-elicitation")
(declare-function agent-shell-elicitation--blocker "agent-shell-elicitation")
(declare-function agent-shell-elicitation--respond "agent-shell-elicitation")
(declare-function agent-shell--prompt-input-start "agent-shell-prompt")
(declare-function agent-shell--prompt-queue-enqueue "agent-shell-prompt-queue")
(declare-function agent-shell--prompt-queue-process-next "agent-shell-prompt-queue")
(declare-function agent-shell--send-permission-response "agent-shell")
(declare-function agent-shell-markdown-reconstruct "agent-shell-markdown")
(declare-function agent-shell-viewport--buffer "agent-shell-viewport")
(declare-function agent-shell-viewport--prompt "agent-shell-viewport")
(declare-function loki-assistant-status-trigger-sync "loki-assistant-monitor")
(declare-function loki-assistant-agent-shell--copy-to-data-dir "loki-assistant-agent-shell")

(defvar agent-shell--state)
(defvar agent-shell-prefer-viewport-interaction)

;; 块和批次大小按字符数计算，留出 UTF-8 与 JSON 转义空间。
(defconst loki-assistant-agent-shell-stream--block-size 2048)
(defconst loki-assistant-agent-shell-stream--batch-size 20)
(defconst loki-assistant-agent-shell-stream--journal-limit 128)
(defconst loki-assistant-agent-shell-stream--revision-bits 17)
(defconst loki-assistant-agent-shell-stream--attachment-limit (* 2 1024 1024))
(defconst loki-assistant-agent-shell-stream--permission-title-limit 2048)

(cl-defstruct loki-assistant-agent-shell-stream--state
  tick blocks (revision 0) snapshot-index (batches (make-hash-table :test #'eql)) epoch-end)

(defvar-local loki-assistant-agent-shell-stream--state nil)
(defvar-local loki-assistant-agent-shell-stream--recent-state nil)
(defvar-local loki-assistant-agent-shell-stream--current-state nil)
(defvar-local loki-assistant-agent-shell-stream--init-subscription nil)
(defvar-local loki-assistant-agent-shell-stream--clients nil)
(defvar-local loki-assistant-agent-shell-stream--flush-timer nil)
(defvar loki-assistant-agent-shell-stream--epoch-sequence nil)

(defconst loki-assistant-agent-shell-stream--attachment-prefix "file:./.loki-attachments/")
(defvar-local loki-assistant-agent-shell-stream--attachment-directory nil)
(defvar-local loki-assistant-agent-shell-stream--attachment-versions nil)
(defvar-local loki-assistant-agent-shell-stream--attachment-files nil)
(defvar-local loki-assistant-agent-shell-stream--uploads nil)
(defvar-local loki-assistant-agent-shell-stream--attachment-tick nil)
(defvar-local loki-assistant-agent-shell-stream--attachment-timer nil)

(defun loki-assistant-agent-shell-stream--clear-attachments (&rest _)
  "释放当前会话保存的附件版本。"
  (when loki-assistant-agent-shell-stream--attachment-timer
    (cancel-timer loki-assistant-agent-shell-stream--attachment-timer))
  (when loki-assistant-agent-shell-stream--attachment-directory
    (ignore-errors (delete-directory loki-assistant-agent-shell-stream--attachment-directory t)))
  (setq loki-assistant-agent-shell-stream--attachment-directory nil
        loki-assistant-agent-shell-stream--attachment-versions nil
        loki-assistant-agent-shell-stream--attachment-files nil
        loki-assistant-agent-shell-stream--uploads nil
        loki-assistant-agent-shell-stream--attachment-tick nil
        loki-assistant-agent-shell-stream--attachment-timer nil))

(defun loki-assistant-agent-shell-stream--local-reference-p (source)
  "判断 SOURCE 是否可能是会话中的普通本地附件引用。"
  (and (not (string-prefix-p loki-assistant-agent-shell-stream--attachment-prefix source))
       (not (string-match-p "\\`\\(?:[#?]\\|//\\)" source))
       (or (string-prefix-p "file:" source)
           (not (string-match-p "\\`[[:alpha:]][[:alnum:]+.-]*:" source)))))

(defun loki-assistant-agent-shell-stream--ensure-attachment-directory ()
  "准备会话附件目录与清理钩子。"
  (unless loki-assistant-agent-shell-stream--attachment-directory
    (setq loki-assistant-agent-shell-stream--attachment-directory
          (make-temp-file "loki-agent-attachments-" t)
          loki-assistant-agent-shell-stream--attachment-versions (make-hash-table :test #'equal)
          loki-assistant-agent-shell-stream--attachment-files (make-hash-table :test #'equal)
          loki-assistant-agent-shell-stream--uploads (make-hash-table :test #'equal))
    (add-hook 'kill-buffer-hook #'loki-assistant-agent-shell-stream--clear-attachments nil t)
    (add-hook 'change-major-mode-hook #'loki-assistant-agent-shell-stream--clear-attachments nil t))
  (unless loki-assistant-agent-shell-stream--uploads
    (setq loki-assistant-agent-shell-stream--uploads (make-hash-table :test #'equal)))
  loki-assistant-agent-shell-stream--attachment-directory)

(defun loki-assistant-agent-shell-stream--capture-attachment (key source file)
  "为消息 KEY 中的 SOURCE 保存本机 FILE 的首次导出内容。"
  (when (loki-assistant-agent-shell-stream--local-reference-p source)
    (let ((reference (cons key source)))
      (or (and loki-assistant-agent-shell-stream--attachment-versions
               (gethash reference loki-assistant-agent-shell-stream--attachment-versions))
          (ignore-errors
            (when-let* (file
                        (data (loki-assistant-agent-shell-stream--local-attachment-bytes file))
                        (name (file-name-nondirectory file)))
              (let* ((directory (loki-assistant-agent-shell-stream--ensure-attachment-directory))
                     (token (secure-hash 'sha256 (format "%s\n%S" directory reference)))
                     (version (concat loki-assistant-agent-shell-stream--attachment-prefix
                                      token "/" (url-hexify-string name)))
                     (snapshot (expand-file-name token directory))
                     (coding-system-for-write 'no-conversion))
                (write-region data nil snapshot nil 'silent nil 'excl)
                (set-file-modes snapshot #o600)
                (puthash version (cons name snapshot) loki-assistant-agent-shell-stream--attachment-files)
                (puthash reference version loki-assistant-agent-shell-stream--attachment-versions))))))))

(cl-defstruct loki-assistant-agent-shell-stream--upload
  scope id path source name mime bytes sha256 referenced)

(defun loki-assistant-agent-shell-stream--upload-get (key)
  "查找当前会话上传表中的 KEY。"
  (when loki-assistant-agent-shell-stream--uploads
    (gethash key loki-assistant-agent-shell-stream--uploads)))

(defun loki-assistant-agent-shell-stream--upload-image-p (upload)
  "判断 UPLOAD 是否应使用 Agent Shell 的图片上下文。"
  (string-prefix-p "image/" (loki-assistant-agent-shell-stream--upload-mime upload)))

(defun loki-assistant-agent-shell-stream--upload-image-key (upload)
  "返回 UPLOAD 在上传表中的项目图片路径键。"
  (cons :image (loki-assistant-agent-shell-stream--upload-id upload)))

(defun loki-assistant-agent-shell-stream--saved-upload-image (upload)
  "返回仍与 UPLOAD 原图摘要一致的项目图片路径。"
  (ignore-errors
    (when-let* ((path (loki-assistant-agent-shell-stream--upload-get
                       (loki-assistant-agent-shell-stream--upload-image-key upload)))
                ((file-regular-p path))
                (data (loki-assistant-agent-shell-stream--bounded-file-bytes path))
                ((equal (secure-hash 'sha256 data)
                        (loki-assistant-agent-shell-stream--upload-sha256 upload))))
      path)))

(defun loki-assistant-agent-shell-stream--upload-keys (upload)
  "返回 UPLOAD 在当前会话中的查询键。"
  (list (loki-assistant-agent-shell-stream--upload-id upload)
        (cons (loki-assistant-agent-shell-stream--upload-scope upload)
              (loki-assistant-agent-shell-stream--upload-sha256 upload))
        (loki-assistant-agent-shell-stream--upload-path upload)
        (loki-assistant-agent-shell-stream--upload-source upload)))

(defun loki-assistant-agent-shell-stream--upload-result (upload)
  "将 UPLOAD 转为网关响应。"
  (if upload
      (list '(kind . "found")
            (cons 'id (loki-assistant-agent-shell-stream--upload-id upload))
            (cons 'path (loki-assistant-agent-shell-stream--upload-path upload))
            (cons 'source (loki-assistant-agent-shell-stream--upload-source upload))
            (cons 'name (loki-assistant-agent-shell-stream--upload-name upload))
            (cons 'mime (loki-assistant-agent-shell-stream--upload-mime upload))
            (cons 'bytes (loki-assistant-agent-shell-stream--upload-bytes upload))
            (cons 'sha256 (loki-assistant-agent-shell-stream--upload-sha256 upload)))
    '((kind . "not_found"))))

(defun loki-assistant-agent-shell-stream--upload-content (scope name mime data sha256)
  "为 SCOPE 登记通过校验的 NAME、MIME、DATA 和 SHA256。"
  (let* ((scope-key (secure-hash 'sha256 scope))
         (source (concat loki-assistant-agent-shell-stream--attachment-prefix
                         scope-key "/" sha256 "/" (url-hexify-string name))))
    (if (> (string-bytes source) 4096)
        '((kind . "invalid"))
      (loki-assistant-agent-shell-stream--upload-result
       (or (loki-assistant-agent-shell-stream--upload-get (cons scope sha256))
           (let* ((root (loki-assistant-agent-shell-stream--ensure-attachment-directory))
                  (directory (expand-file-name scope-key root))
                  (suffix (file-name-extension name))
                  (extension (if (and suffix (string-match-p (rx bos (repeat 1 32 alnum) eos) suffix))
                                 suffix "bin"))
                  (path (expand-file-name (concat sha256 "." extension) directory))
                  (id (secure-hash 'sha256 (make-temp-name path)))
                  (upload (make-loki-assistant-agent-shell-stream--upload
                           :scope scope :id id :path path :source source :name name
                           :mime mime :bytes (length data) :sha256 sha256)))
             (make-directory directory t)
             (let ((temporary (make-temp-file (expand-file-name ".upload-" directory)))
                   (coding-system-for-write 'no-conversion))
               (unwind-protect
                   (progn
                     (write-region data nil temporary nil 'silent)
                     (rename-file temporary path t))
                 (when (file-exists-p temporary) (delete-file temporary))))
             (dolist (key (loki-assistant-agent-shell-stream--upload-keys upload))
               (puthash key upload loki-assistant-agent-shell-stream--uploads))
             upload))))))

(defun loki-assistant-agent-shell-upload-attachment (session-id scope payload-path)
  "读取网关的 PAYLOAD-PATH，将附件登记到 SESSION-ID 的 SCOPE 中。"
  (json-encode
   (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
       (condition-case nil
           (let* ((payload (with-temp-buffer
                             (insert-file-contents payload-path nil 0 (* 3 1024 1024))
                             (json-parse-buffer :object-type 'alist)))
                  (name (alist-get 'name payload))
                  (mime (alist-get 'mime payload))
                  (encoded (alist-get 'data payload))
                  (sha256 (alist-get 'sha256 payload))
                  (data (and (stringp encoded)
                             (ignore-errors (base64-decode-string encoded)))))
             (if (and (stringp name) (not (string-blank-p name)) (not (member name '("." "..")))
                      (<= (string-bytes name) 4096) (not (string-match-p "[/\\\\[:cntrl:]]" name))
                      (stringp mime) (let ((case-fold-search nil))
                                       (string-match-p
                                        (rx bos (+ (any "a-z0-9!#$&^_.+-"))
                                            "/" (+ (any "a-z0-9!#$&^_.+-")) eos) mime))
                      data (<= (length data) loki-assistant-agent-shell-stream--attachment-limit)
                      (equal encoded (base64-encode-string data t))
                      (equal sha256 (secure-hash 'sha256 data))
                      (or (not (string-prefix-p "image/" mime))
                          (equal mime (loki-assistant-agent-shell-stream--image-mime data))))
                 (with-current-buffer buffer
                   (loki-assistant-agent-shell-stream--upload-content scope name mime data sha256))
               '((kind . "invalid"))))
         (json-parse-error '((kind . "invalid")))
         (file-error '((kind . "unavailable"))))
     '((kind . "missing")))))

(defun loki-assistant-agent-shell-find-upload (session-id scope sha256)
  "查询 SESSION-ID 内 SCOPE 已上传的 SHA256。"
  (json-encode
   (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
       (with-current-buffer buffer
         (loki-assistant-agent-shell-stream--upload-result
          (loki-assistant-agent-shell-stream--upload-get (cons scope sha256))))
     '((kind . "missing")))))

(defun loki-assistant-agent-shell-release-upload (session-id scope upload-id)
  "释放 SESSION-ID 中 SCOPE 未提交的 UPLOAD-ID。"
  (json-encode
   (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
       (with-current-buffer buffer
         (let ((upload (loki-assistant-agent-shell-stream--upload-get upload-id)))
           (cond
            ((not (and upload (equal scope (loki-assistant-agent-shell-stream--upload-scope upload))))
             '((kind . "not_found")))
            ((loki-assistant-agent-shell-stream--upload-referenced upload) '((kind . "referenced")))
            (t
             (condition-case nil
                 (progn
                   (delete-file (loki-assistant-agent-shell-stream--upload-path upload))
                   (dolist (key (loki-assistant-agent-shell-stream--upload-keys upload))
                     (remhash key loki-assistant-agent-shell-stream--uploads))
                   '((kind . "released")))
               (file-error '((kind . "unavailable"))))))))
     '((kind . "missing")))))

(defun loki-assistant-agent-shell-stream--version-attachment (key source)
  "为消息 KEY 的 SOURCE 复用上传版本或保存本机文件快照。"
  (when (loki-assistant-agent-shell-stream--local-reference-p source)
    (or (and loki-assistant-agent-shell-stream--attachment-versions
             (gethash (cons key source) loki-assistant-agent-shell-stream--attachment-versions))
        (when-let* ((file (ignore-errors
                            (loki-assistant-agent-shell-stream--local-attachment-path source))))
          (if-let* ((upload (loki-assistant-agent-shell-stream--upload-get file)))
              (when (loki-assistant-agent-shell-stream--upload-referenced upload)
                (loki-assistant-agent-shell-stream--upload-source upload))
            (loki-assistant-agent-shell-stream--capture-attachment key source file))))))

(defconst loki-assistant-agent-shell-stream--local-link
  (rx (or (seq "](" (or (seq "<" (group (+ (not (any ">\n")))) ">")
                      (group (+ (or (not (any "()<> \t\n"))
                                    (seq "(" (* (not (any "()\n"))) ")")))))
               (or ")" (seq (+ (any " \t")) (any "\"'"))))
          (seq "[[" (group (+ (not (any "]\n")))) "]" (any "[]")))))

(defun loki-assistant-agent-shell-stream--version-links (key text)
  "为消息 KEY 的 TEXT 改写本地附件链接，保留原有显示文字。"
  (let ((position 0) (search-position 0) parts)
    (while (string-match loki-assistant-agent-shell-stream--local-link text search-position)
      (let* ((group (cond ((match-beginning 1) 1) ((match-beginning 2) 2) (t 3)))
             (start (match-beginning group))
             (end (match-end group))
             (source (substring text start end)))
        (setq search-position (match-end 0))
        (when-let* ((version (save-match-data
                              (loki-assistant-agent-shell-stream--version-attachment key source))))
          (push (substring text position start) parts)
          (push version parts)
          (setq position end))))
    (if parts
        (apply #'concat (nreverse (cons (substring text position) parts)))
      text)))

(defun loki-assistant-agent-shell-stream--reset-revision (state)
  "为 STATE 启用新版本范围，避免重启后误用旧游标。"
  (unless loki-assistant-agent-shell-stream--epoch-sequence
    (let* ((seed (format "%s:%s:%s" before-init-time (emacs-pid) (random)))
           (digest (secure-hash 'sha256 seed)))
      ;; 版本只占 53 位，在 JavaScript 中也可精确表示。
      (setq loki-assistant-agent-shell-stream--epoch-sequence
            (string-to-number (substring digest 0 9) 16))))
  (let* ((bits loki-assistant-agent-shell-stream--revision-bits)
         (epoch-limit (ash 1 (- 53 bits)))
         (epoch (setq loki-assistant-agent-shell-stream--epoch-sequence
                      (mod (1+ loki-assistant-agent-shell-stream--epoch-sequence) epoch-limit)))
         (start (ash epoch bits)))
    (setf (loki-assistant-agent-shell-stream--state-revision state) start
          (loki-assistant-agent-shell-stream--state-epoch-end state) (+ start (1- (ash 1 bits))))))

(defun loki-assistant-agent-shell-stream--plain (text)
  "从 TEXT 去掉 UI 属性和非打印字符，保留换行。"
  (replace-regexp-in-string "[\0-\10\13\14\16-\37\177]" "" (substring-no-properties text)))

(defun loki-assistant-agent-shell-stream--kind (id)
  "从 Agent Shell 的片段 ID 推导展示类型。"
  (cond ((string-match-p "user_message_chunk" id) "user")
        ((string-match-p "agent_message_chunk" id) "assistant")
        ((string-match-p "agent_thought_chunk" id) "thought")
        ((string-match-p "permission" id) "permission")
        ((string-match-p "-elicitation-" id) "form")
        ((string-match-p "activity\\|tool\\|exec" id) "tool")
        (t "system")))

(defun loki-assistant-agent-shell-stream--link-file-mentions (text)
  "在已提交的用户正文 TEXT 中把可读取的文件引用导出为 Markdown 链接。"
  (if (not (fboundp 'agent-shell--parse-file-mentions))
      text
    (let ((position 0) parts)
      (dolist (mention (agent-shell--parse-file-mentions text))
        (let* ((start (alist-get :start mention))
               (end (alist-get :end mention))
               (path (alist-get :path mention))
               (source (and path (concat "file:" (url-hexify-string path))))
               (known (and source loki-assistant-agent-shell-stream--attachment-versions
                           (catch 'known
                             (maphash (lambda (reference _version)
                                        (when (equal (cdr reference) source)
                                          (throw 'known t)))
                                      loki-assistant-agent-shell-stream--attachment-versions))))
               (file (and source (not known) (ignore-errors
                                              (loki-assistant-agent-shell-stream--local-attachment-path source))))
               (upload (and file (loki-assistant-agent-shell-stream--upload-get file))))
          (when (or known file)
            ;; Agent Shell 的起始位置有时包含 @ 前的一个字符。
            (unless (eq (aref text start) ?@)
              (setq start (1+ start)))
            (push (substring text position start) parts)
            (push (format "%s[%s](%s)"
                          (if (and upload (loki-assistant-agent-shell-stream--upload-referenced upload)
                                   (loki-assistant-agent-shell-stream--upload-image-p upload))
                              "!" "")
                          (replace-regexp-in-string "[][\\\\]" (lambda (match) (concat "\\" match))
                                                    (file-name-nondirectory (or file path)) nil t)
                          source)
                  parts)
            (setq position end))))
      (apply #'concat (nreverse (cons (substring text position) parts))))))

(defun loki-assistant-agent-shell-stream--user-text (start end &optional reconstruct)
  "导出 START 到 END 的用户文本及附件。RECONSTRUCT 恢复正文的 Markdown。"
  (let (parts)
    (while (< start end)
      (let* ((next (next-single-property-change start 'agent-shell-context-image nil end))
             (image (get-text-property start 'agent-shell-context-image))
             (display (and image (get-text-property start 'display)))
             (file (when (eq (car-safe display) 'image)
                     (plist-get (cdr display) :file))))
        (when image
          (setq next (next-single-property-change start 'display nil next)))
        (push (cond
               ((and (stringp file) (not (file-remote-p file)))
                ;; 将路径作为一个 URL 编码，保留空格、非 ASCII 字符和括号。
                (format "\n\n![图片](%s)\n\n" (url-hexify-string (expand-file-name file))))
               ((and reconstruct (fboundp 'agent-shell-markdown-reconstruct))
                (agent-shell-markdown-reconstruct start next))
               (t (buffer-substring-no-properties start next)))
              parts)
        (setq start next)))
    (loki-assistant-agent-shell-stream--link-file-mentions (apply #'concat (nreverse parts)))))

(defun loki-assistant-agent-shell-stream--submitted-user-text (start end)
  "提取 START 到 END 中已冻结的提示正文，跳过提示符和 steer 标签。"
  (let (parts)
    (while (< start end)
      (let ((next (min (next-single-property-change start 'field nil end)
                       (next-single-property-change start 'read-only nil end)
                       (next-single-property-change start 'agent-shell-steer-prefix nil end))))
        (when (and (null (get-text-property start 'field))
                   (get-text-property start 'read-only)
                   (not (get-text-property start 'agent-shell-steer-prefix)))
          (push (loki-assistant-agent-shell-stream--user-text start next) parts))
        (setq start next)))
    (apply #'concat (nreverse parts))))

(defun loki-assistant-agent-shell-stream--pending-tool-call (id)
  "按对话框片段 ID 反查仍待确认的工具调用，返回 (标识 . 数据)。

Agent Shell 为待确认请求渲染两个片段：工具调用记录片段以工具调用标识
结尾（如 `1-call_demo'），回应后保留；对话框片段的 block-id 为
`permission-<工具调用标识>'（如 `1-permission-call_demo'），回应后删除。
只有后者代表仍待确认的交互入口，调用方可能已追加 `:序号' 后缀。"
  (when (and (stringp id) agent-shell--state)
    (let ((base (replace-regexp-in-string ":[0-9]+\\'" "" id)))
      (seq-find (lambda (entry)
                  (let ((tool-call-id (car entry)))
                    (and (stringp tool-call-id)
                         (not (string-empty-p tool-call-id))
                         (map-elt (cdr entry) :permission-request-id)
                         (string-suffix-p (format "-permission-%s" tool-call-id) base))))
                (append (map-elt agent-shell--state :tool-calls) nil)))))

(defun loki-assistant-agent-shell-stream--permission-options (tool-call)
  "返回 TOOL-CALL 中可用于远程确认的选项列表。"
  (delq nil
        (mapcar (lambda (action)
                  (let ((option-id (map-elt action :option-id))
                        (kind (map-elt action :kind))
                        (label (or (map-elt action :option) (map-elt action :name))))
                    (when (and (stringp option-id) (not (string-empty-p option-id))
                               (stringp kind) (not (string-empty-p kind))
                               (stringp label) (not (string-empty-p label)))
                      `((option_id . ,option-id)
                        (kind . ,kind)
                        (label . ,(string-trim (loki-assistant-agent-shell-stream--plain label)))))))
                (map-elt tool-call :permission-actions))))

(defun loki-assistant-agent-shell-stream--permission (id)
  "为片段 ID 生成待确认权限请求的结构化描述，不可用时返回 nil。"
  (when-let* ((entry (loki-assistant-agent-shell-stream--pending-tool-call id))
              (tool-call (cdr entry))
              (options (loki-assistant-agent-shell-stream--permission-options tool-call)))
    (let* ((title (ignore-errors (agent-shell--permission-title :tool-call tool-call)))
           (title (and (stringp title)
                       (string-trim (loki-assistant-agent-shell-stream--plain title))))
           (tool-kind (map-elt tool-call :kind)))
      `((id . ,(car entry))
        ,@(when (and title (not (string-empty-p title)))
            `((title . ,(substring title 0 (min (length title)
                                                loki-assistant-agent-shell-stream--permission-title-limit)))))
        ,@(when (and (stringp tool-kind) (not (string-empty-p tool-kind)))
            `((tool_kind . ,tool-kind)))
        (options . ,(vconcat options))))))

(defun loki-assistant-agent-shell-stream--form-entry (id)
  "按完整片段 ID 查找本轮仍待回应的表单，保留请求标识中的冒号。"
  (when (and (stringp id) (string-match-p "-elicitation-" id))
    (let ((turn (map-elt agent-shell--state :request-count)))
      (seq-find (lambda (entry)
                  (and (eq (map-elt (cdr entry) :status) 'pending)
                       (equal id (format "%s-elicitation-%s" turn (car entry)))))
                (map-elt agent-shell--state :elicitations)))))

(defun loki-assistant-agent-shell-stream--form-option (option)
  "导出 OPTION 的显示名称、说明与预览。"
  (let ((details (delq nil (list (map-elt option :description) (map-elt option :preview)))))
    `((value . ,(map-elt option :value))
      (title . ,(map-elt option :title))
      ,@(when details `((description . ,(string-join details "\n")))))))

(defun loki-assistant-agent-shell-stream--form-field (field values)
  "导出 FIELD 及其在 VALUES 中的当前值，自定义回答保留为独立文本字段。"
  (let* ((key (map-elt field :key))
         (type (map-elt field :type))
         (answer (assoc key values)))
    `((key . ,key)
      (type . ,(symbol-name type))
      (title . ,(or (map-elt field :title) (and (map-elt field :folded-into) "其他") key))
      ,@(when-let* ((description (map-elt field :description)))
          `((description . ,description)))
      (required . ,(if (map-elt field :required) t :json-false))
      (options . ,(vconcat (mapcar #'loki-assistant-agent-shell-stream--form-option
                                   (map-elt field :options))))
      ,@(when answer
          `((value . ,(pcase type
                        ('multi-select (vconcat (cdr answer)))
                        ('boolean (if (cdr answer) t :json-false))
                        (_ (cdr answer)))))))))

(defun loki-assistant-agent-shell-stream--form (id)
  "为片段 ID 生成待回应的 Agent Shell 表单。"
  (when-let* ((entry (loki-assistant-agent-shell-stream--form-entry id))
              (form (cdr entry)))
    `((id . ,id)
      ,@(when-let* ((message (map-elt form :message))) `((message . ,message)))
      (fields . ,(vconcat
                  (mapcar (lambda (field)
                            (loki-assistant-agent-shell-stream--form-field
                             field (map-elt form :values)))
                          (map-elt form :fields)))))))

(defun loki-assistant-agent-shell-stream--fragment (from to state)
  "提取 FROM 到 TO 的片段 STATE 及其折叠信息。"
  (let* ((id (alist-get :qualified-id state))
         (group (eq (alist-get :kind state) 'group))
         (kind (if group "group" (loki-assistant-agent-shell-stream--kind id)))
         labels body indicator)
    (unless (string-prefix-p "bootstrapping-" id)
      (while (< from to)
        (let* ((section (get-text-property from 'agent-shell-ui-section))
               (next (next-single-property-change from 'agent-shell-ui-section nil to)))
          (pcase section
            ((or 'label-left 'label-right)
             (push (buffer-substring-no-properties from next) labels))
            ('body
             (push (cond ((equal kind "user") (loki-assistant-agent-shell-stream--user-text from next t))
                         ((fboundp 'agent-shell-markdown-reconstruct)
                          (agent-shell-markdown-reconstruct from next))
                         (t (buffer-substring-no-properties from next)))
                   body))
            ('indicator (setq indicator t)))
          (setq from next)))
      (let* ((title (string-trim (loki-assistant-agent-shell-stream--plain
                                  (string-join (nreverse labels) " "))))
             (content (string-trim (loki-assistant-agent-shell-stream--plain
                                    (apply #'concat (nreverse body)))))
             (permission (loki-assistant-agent-shell-stream--permission id))
             (form (loki-assistant-agent-shell-stream--form id))
             (kind (cond (form "form") (permission "permission") (t kind))))
        ;; 片段 ID 由各 Agent 自行拼接，未必含 permission 字样，因此以是否存在
        ;; 待确认请求为准判定类型；待确认时即使正文为空也要导出该块。
        (unless (and (string-empty-p title) (string-empty-p content)
                     (null permission) (null form))
          ;; 普通正文虽然也有 :collapsed，但没有实际折叠控件。
          (list id kind title content (alist-get :group-id state)
                (when (or group (and indicator (not (string-empty-p title)) body))
                  (if (alist-get :collapsed state) t :json-false))
                permission form))))))

(defun loki-assistant-agent-shell-stream--blocks (&optional original-links)
  "读取当前 Shell 已提交区域。ORIGINAL-LINKS 保留原始附件链接。"
  (save-restriction
    (widen)
    (let ((position (point-min))
          ;; 持久提示符与进程标记之后属于输入区。
          (end (or (ignore-errors (agent-shell--live-prompt-start))
                   (when-let* ((process (get-buffer-process (current-buffer)))
                               ((processp process)))
                     (marker-position (process-mark process)))
                   (point-min)))
          (counts (make-hash-table :test #'equal))
          (groups (make-hash-table :test #'equal))
          rows)
      (while (< position end)
        (let* ((state (get-text-property position 'agent-shell-ui-state))
               (next (next-single-property-change position 'agent-shell-ui-state nil end))
               (id (alist-get :qualified-id state))
               (fragment
                (if (and (stringp id)
                         (not (and (string-suffix-p "-steered-user_message_chunk" id)
                                   (null (get-text-property position 'agent-shell-ui-section)))))
                    (loki-assistant-agent-shell-stream--fragment position next state)
                  (let ((content (string-trim
                                  (loki-assistant-agent-shell-stream--plain
                                   (loki-assistant-agent-shell-stream--submitted-user-text position next)))))
                    (unless (string-empty-p content)
                      (list (or id "submitted-user") "user" "" content nil nil nil nil))))))
          (when fragment
            (pcase-let ((`(,id ,kind ,title ,body ,group-id ,collapsed ,permission ,form) fragment))
              ;; 位置会随前文更新而移动。使用片段标识与同名片段出现次序。
              (let* ((count (1+ (gethash id counts 0)))
                     (key (format "%s:%d" id count))
                     (parent (and group-id (gethash group-id groups)))
                     (body (if original-links body
                             (loki-assistant-agent-shell-stream--version-links key body)))
                     (offset 0)
                     (length (length body)))
                (puthash id count counts)
                (when (equal kind "group")
                  (puthash id key groups))
                (while (or (zerop offset) (< offset length))
                  (let ((first (zerop offset)))
                    (push `((id . ,(if first key (format "%s:%d" key offset)))
                            (kind . ,(if first kind "continuation"))
                            ,@(when (if first parent key)
                                `((parent_id . ,(if first parent key))))
                            ,@(when (and first collapsed) `((collapsed . ,collapsed)))
                            ,@(when (and first permission) `((permission . ,permission)))
                            ,@(when (and first form) `((form . ,form)))
                            ,@(when (and first (not (string-empty-p title)))
                                `((title . ,(substring title 0 (min 256 (length title))))))
                            (text . ,(substring body offset (min length (+ offset loki-assistant-agent-shell-stream--block-size)))))
                          rows))
                  (cl-incf offset loki-assistant-agent-shell-stream--block-size)))))
          (setq position next)))
      (nreverse rows))))

(defun loki-assistant-agent-shell-stream--capture-attachments (buffer)
  "保存 BUFFER 已提交消息引用的本地附件。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (unless (eql (buffer-modified-tick) loki-assistant-agent-shell-stream--attachment-tick)
        (loki-assistant-agent-shell-stream--blocks)
        (setq loki-assistant-agent-shell-stream--attachment-tick (buffer-modified-tick))))))

(defun loki-assistant-agent-shell-stream--capture-attachments-later (buffer)
  "在提交命令完成后保存 BUFFER 中刚提交的附件。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq loki-assistant-agent-shell-stream--attachment-timer nil)
      (loki-assistant-agent-shell-stream--capture-attachments buffer))))

(defun loki-assistant-agent-shell-stream-capture-event (event)
  "处理当前会话中需要保存附件的 EVENT。"
  (loki-assistant-agent-shell-stream--capture-attachments (current-buffer))
  (when (and (eq event 'input-submitted)
             (not loki-assistant-agent-shell-stream--attachment-timer))
    (setq loki-assistant-agent-shell-stream--attachment-timer
          (run-at-time 0 nil #'loki-assistant-agent-shell-stream--capture-attachments-later (current-buffer)))))

(defun loki-assistant-agent-shell-stream--capture-rendered-attachments (state chunk)
  "在 Agent Shell 绘制流式回复后保存已显示的附件。"
  (when-let* ((body (map-elt chunk :body))
              ((string-match-p (rx (any ")]")) body))
              (buffer (map-elt state :buffer)))
    (loki-assistant-agent-shell-stream--capture-attachments buffer)))

(defun loki-assistant-agent-shell-stream--chunks (blocks)
  "将 BLOCKS 分成可发送的批次，空会话也生成一个批次。"
  (or (seq-partition blocks loki-assistant-agent-shell-stream--batch-size) (list nil)))

(defun loki-assistant-agent-shell-stream--event (kind revision chunk &optional snapshot-end)
  "构造 KIND、REVISION 和 CHUNK 的事件，附上快照结束版本 SNAPSHOT-END。"
  `((kind . ,kind) (revision . ,revision) (blocks . ,(vconcat chunk))
    ,@(when snapshot-end `((snapshot_end_revision . ,snapshot-end)))))

(defun loki-assistant-agent-shell-stream--enqueue (state kind blocks)
  "在 STATE 中按批次追加 KIND 和 BLOCKS。"
  (when (equal kind "snapshot")
    (clrhash (loki-assistant-agent-shell-stream--state-batches state))
    (setf (loki-assistant-agent-shell-stream--state-snapshot-index state)
          (1+ (loki-assistant-agent-shell-stream--state-revision state))))
  (let* ((chunks (loki-assistant-agent-shell-stream--chunks blocks))
         (snapshot-end (when (equal kind "snapshot")
                         (+ (loki-assistant-agent-shell-stream--state-revision state) (length chunks)))))
    (dolist (chunk chunks)
      (let ((revision (cl-incf (loki-assistant-agent-shell-stream--state-revision state))))
        (puthash revision (loki-assistant-agent-shell-stream--event kind revision chunk snapshot-end)
                 (loki-assistant-agent-shell-stream--state-batches state)))
      (setq kind "update" snapshot-end nil))))

(defun loki-assistant-agent-shell-stream--recent (blocks count)
  "返回从最后 COUNT 个用户提问开始的内容，保留祖先和完整正文。

逻辑记录以 `user' 块为边界。Agent 追加的 Context、工具块和系统块不
会消耗 COUNT，因此最近一条记录始终从用户提问开始。"
  (let* ((user-indices
          (cl-loop for row in blocks
                   for index from 0
                   when (equal (alist-get 'kind row) "user") collect index))
         (anchor (nth (1- count) (reverse user-indices)))
         (included (make-hash-table :test #'equal)))
    (if (null anchor)
        blocks
      ;; 先保留从目标用户提问到末尾的所有块。
      (dolist (row (nthcdr anchor blocks))
        (puthash (alist-get 'id row) t included))
      ;; 再补上这些块引用的分组祖先，直到关系闭合。
      (let (changed)
        (cl-loop do
                 (setq changed nil)
                 (dolist (row blocks)
                   (when (and (gethash (alist-get 'id row) included)
                              (alist-get 'parent_id row)
                              (not (gethash (alist-get 'parent_id row) included)))
                     (puthash (alist-get 'parent_id row) t included)
                     (setq changed t)))
                 while changed))
      (seq-filter (lambda (row)
                    (or (gethash (alist-get 'id row) included)
                        (and (equal (alist-get 'kind row) "continuation")
                             (gethash (alist-get 'parent_id row) included))))
                  blocks))))

(defun loki-assistant-agent-shell-stream--current (blocks)
  "返回当前 Agent Shell 请求周期中的所有片段。"
  (let* ((request-count (and agent-shell--state
                             (map-elt agent-shell--state :request-count)))
         (prefix (and request-count (format "%s-" request-count)))
         (submitted (and request-count (format "submitted-user:%s" request-count))))
    (if (not prefix)
        nil
      (seq-filter
       (lambda (row)
         (let ((id (alist-get 'id row)))
           (or (and (stringp id) (string-prefix-p prefix id))
               (equal id submitted))))
       blocks))))

(defun loki-assistant-agent-shell-stream--refresh (state &optional recent scope)
  "更新 STATE 的片段和变更记录。"
  (let ((tick (buffer-modified-tick))
        (json-false :json-false))
    (unless (eql tick (loki-assistant-agent-shell-stream--state-tick state))
      (let* ((old (loki-assistant-agent-shell-stream--state-blocks state))
             (all-blocks (loki-assistant-agent-shell-stream--blocks))
             (blocks (cond
                     ((or (eq scope 'current) (equal scope "current"))
                      (loki-assistant-agent-shell-stream--current all-blocks))
                     (recent (loki-assistant-agent-shell-stream--recent all-blocks recent))
                     (t all-blocks)))
             (rest blocks) (reset nil) changes)
        (dolist (row old)
          (if (equal (alist-get 'id row) (alist-get 'id (car rest)))
              (unless (equal row (car rest)) (push (car rest) changes))
            (setq reset t))
          (setq rest (cdr rest)))
        (let ((max-batches (max 1 (ceiling (length blocks) loki-assistant-agent-shell-stream--batch-size))))
          (when (> (+ (loki-assistant-agent-shell-stream--state-revision state) max-batches)
                   (loki-assistant-agent-shell-stream--state-epoch-end state))
            (loki-assistant-agent-shell-stream--reset-revision state)
            (setq reset t)))
        (cond
         ((or reset (not (loki-assistant-agent-shell-stream--state-snapshot-index state))
              (>= (hash-table-count (loki-assistant-agent-shell-stream--state-batches state))
                  (+ loki-assistant-agent-shell-stream--journal-limit
                     (/ (length blocks) loki-assistant-agent-shell-stream--batch-size))))
          (loki-assistant-agent-shell-stream--enqueue state "snapshot" blocks))
         ((or changes rest)
          (loki-assistant-agent-shell-stream--enqueue state "update" (nconc (nreverse changes) rest))))
        (setf (loki-assistant-agent-shell-stream--state-tick state) tick
              (loki-assistant-agent-shell-stream--state-blocks state) blocks)))))

(defun loki-assistant-agent-shell-stream--current-state (recent &optional scope)
  "返回当前 buffer 的会话状态，可按 RECENT 或 SCOPE 限制范围。"
  (let* ((slot (cond
                ((or (eq scope 'current) (equal scope "current"))
                 'loki-assistant-agent-shell-stream--current-state)
                (recent 'loki-assistant-agent-shell-stream--recent-state)
                (t 'loki-assistant-agent-shell-stream--state)))
         (state (symbol-value slot)))
    (unless (and state (ignore-errors (loki-assistant-agent-shell-stream--state-epoch-end state)))
      ;; 已运行 Emacs 可能保留更新前格式的会话状态。
      (setq state (set slot (make-loki-assistant-agent-shell-stream--state)))
      (loki-assistant-agent-shell-stream--reset-revision state))
    (loki-assistant-agent-shell-stream--refresh state recent scope)
    state))

(defun loki-assistant-agent-shell-stream--next-event (state revision)
  "返回 STATE 自 REVISION 之后的下一批事件。"
  (let* ((first (loki-assistant-agent-shell-stream--state-snapshot-index state))
         (last (loki-assistant-agent-shell-stream--state-revision state))
         (next (if (and revision (<= first revision last)) (1+ revision) first)))
    (gethash next (loki-assistant-agent-shell-stream--state-batches state))))

(defun loki-assistant-agent-shell-stream--session-buffer (session-id)
  "按 SESSION-ID 寻找打开的 Agent Shell buffer。"
  (when-let* ((buffer (get-buffer session-id))
              ((memq buffer (agent-shell-buffers))))
    buffer))

(defun loki-assistant-agent-shell-stream-read (session-id revision &optional recent scope)
  "返回 SESSION-ID 自 REVISION 之后的一批可读会话事件 JSON。"
  (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
      (with-current-buffer buffer
        (let ((event (loki-assistant-agent-shell-stream--next-event
                      (loki-assistant-agent-shell-stream--current-state recent scope) revision)))
          (if event (json-encode event) "null")))
    (json-encode `((kind . ,(if revision "closed" "missing")) (revision . ,(or revision 0))))))

(defun loki-assistant-agent-shell-stream--begin-replay (client state)
  "让 CLIENT 从 STATE 捕获一份完整的当前快照。"
  (let* ((chunks (loki-assistant-agent-shell-stream--chunks
                  (loki-assistant-agent-shell-stream--state-blocks state)))
         (last (loki-assistant-agent-shell-stream--state-revision state))
         (first (- (1+ last) (length chunks))))
    (process-put client :replay chunks)
    (process-put client :next first)
    (process-put client :snapshot-end last)
    (process-put client :first first)))

(defun loki-assistant-agent-shell-stream--flush-client (client)
  "发送 CLIENT 等待中的一批内容。"
  (when (and (eq (process-status client) 'open) (process-get client :ready))
    (let* ((revision (process-get client :revision))
           (state (loki-assistant-agent-shell-stream--current-state
                   (process-get client :recent) (process-get client :scope)))
           (first (loki-assistant-agent-shell-stream--state-snapshot-index state))
           (last (loki-assistant-agent-shell-stream--state-revision state)))
      (when (and (not (process-get client :replay))
                 (not (and revision (<= first revision last))))
        (loki-assistant-agent-shell-stream--begin-replay client state))
      (when-let* ((event
                   (if-let* ((chunks (process-get client :replay)))
                       (let* ((next (process-get client :next))
                              (snapshot (equal next (process-get client :first))))
                         (process-put client :replay (cdr chunks))
                         (process-put client :next (1+ next))
                         (loki-assistant-agent-shell-stream--event
                          (if snapshot "snapshot" "update") next (car chunks)
                          (when snapshot (process-get client :snapshot-end))))
                     (loki-assistant-agent-shell-stream--next-event state revision))))
        (process-put client :ready nil)
        (process-put client :revision (alist-get 'revision event))
        (process-send-string client (concat (json-encode event) "\n"))))))

(defun loki-assistant-agent-shell-stream--flush (buffer)
  "提交 BUFFER 的变更并推送给等待下一批的订阅者。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq loki-assistant-agent-shell-stream--flush-timer nil)
      (dolist (client loki-assistant-agent-shell-stream--clients)
        (if (equal (buffer-name) (process-get client :session))
            (condition-case nil
                (loki-assistant-agent-shell-stream--flush-client client)
              (error (delete-process client)))
          (loki-assistant-agent-shell-stream--close-client client))))))

(defun loki-assistant-agent-shell-stream--schedule-flush (&rest _)
  "合并同一小段时间内的 buffer 变更。"
  (unless loki-assistant-agent-shell-stream--flush-timer
    (setq loki-assistant-agent-shell-stream--flush-timer
          (run-at-time 0.03 nil #'loki-assistant-agent-shell-stream--flush (current-buffer)))))

(defun loki-assistant-agent-shell-stream--close-client (client)
  "向 CLIENT 发出关闭事件并断开连接。"
  (ignore-errors
    (process-send-string
     client
     (concat (json-encode `((kind . "closed") (revision . ,(or (process-get client :revision) 0)))) "\n")))
  (delete-process client))

(defun loki-assistant-agent-shell-stream--close-buffer ()
  "关闭当前 buffer 的全部推送连接。"
  (mapc #'loki-assistant-agent-shell-stream--close-client loki-assistant-agent-shell-stream--clients))

(defun loki-assistant-agent-shell-stream--buffer-list-change ()
  "通知订阅者当前 buffer 已改名。"
  (dolist (client loki-assistant-agent-shell-stream--clients)
    (unless (equal (buffer-name) (process-get client :session))
      (loki-assistant-agent-shell-stream--close-client client))))

(defun loki-assistant-agent-shell-stream--client-status (client _event)
  "在 CLIENT 连接或离开时更新订阅。"
  (when-let* ((buffer (process-get client :shell-buffer))
              ((buffer-live-p buffer)))
    (with-current-buffer buffer
      (pcase (process-status client)
        ('open
         (when-let* ((token (process-get client :token)))
           (process-put client :token nil)
           (condition-case nil
               (progn
                 (process-send-string client (concat token "\n"))
                 (process-put client :ready t)
                 (loki-assistant-agent-shell-stream--schedule-flush))
             (error (delete-process client)))))
        ((or 'closed 'failed 'exit 'signal)
         (setq loki-assistant-agent-shell-stream--clients
               (delq client loki-assistant-agent-shell-stream--clients))
         (unless loki-assistant-agent-shell-stream--clients
           (remove-hook 'after-change-functions #'loki-assistant-agent-shell-stream--schedule-flush t)
           (remove-hook 'kill-buffer-hook #'loki-assistant-agent-shell-stream--close-buffer t)
           (remove-hook 'change-major-mode-hook #'loki-assistant-agent-shell-stream--close-buffer t)
           (remove-hook 'buffer-list-update-hook #'loki-assistant-agent-shell-stream--buffer-list-change t)
           (when (timerp loki-assistant-agent-shell-stream--flush-timer)
             (cancel-timer loki-assistant-agent-shell-stream--flush-timer)
             (setq loki-assistant-agent-shell-stream--flush-timer nil))))))))

(defun loki-assistant-agent-shell-stream--client-input (client data)
  "收到 CLIENT 的 DATA 确认后再推送下一批。"
  (when-let* ((buffer (process-get client :shell-buffer))
              ((buffer-live-p buffer)))
    (with-current-buffer buffer
      (if (equal data "\n")
          (progn
            (process-put client :ready t)
            (loki-assistant-agent-shell-stream--schedule-flush))
        (delete-process client)))))

(defun loki-assistant-agent-shell-stream--attach-client (client)
  "将 CLIENT 转接到当前 Agent Shell buffer。"
  (process-put client :shell-buffer (current-buffer))
  (push client loki-assistant-agent-shell-stream--clients)
  (add-hook 'after-change-functions #'loki-assistant-agent-shell-stream--schedule-flush nil t)
  (add-hook 'kill-buffer-hook #'loki-assistant-agent-shell-stream--close-buffer nil t)
  (add-hook 'change-major-mode-hook #'loki-assistant-agent-shell-stream--close-buffer nil t)
  (add-hook 'buffer-list-update-hook #'loki-assistant-agent-shell-stream--buffer-list-change nil t))

(defun loki-assistant-agent-shell-stream--follow-restart (restart &rest arguments)
  "在 RESTART 替换 buffer 后同步状态并继续原会话推送。"
  (let* ((buffer (agent-shell--current-shell))
         (name (buffer-name buffer))
         (clients (and buffer (buffer-local-value 'loki-assistant-agent-shell-stream--clients buffer))))
    (when clients
      (with-current-buffer buffer
        (setq loki-assistant-agent-shell-stream--clients nil)))
    (unwind-protect
        (apply restart arguments)
      (let* ((target (and name (loki-assistant-agent-shell-stream--session-buffer name)))
             (replaced (and target (not (eq target buffer)))))
        (when replaced
          (loki-assistant-status-trigger-sync))
        (dolist (client clients)
          (when (process-live-p client)
            (if target
                (with-current-buffer target
                  (when replaced
                    (process-put client :revision nil)
                    (process-put client :replay nil))
                  (loki-assistant-agent-shell-stream--attach-client client)
                  (loki-assistant-agent-shell-stream--schedule-flush))
              (loki-assistant-agent-shell-stream--close-client client))))))))

(defun loki-assistant-agent-shell-stream-subscribe (session-id port token &optional recent scope)
  "向回环 PORT 的一次性 TOKEN 连接推送 SESSION-ID 的内容，可用 RECENT 限制初始范围。"
  (loki-assistant-agent-shell-stream-resume session-id port token recent scope nil))

(defun loki-assistant-agent-shell-stream-resume (session-id port token recent scope &optional after)
  "向回环 PORT 的一次性 TOKEN 连接推送 SESSION-ID 自 AFTER 之后的内容。
RECENT 可限制会话范围，SCOPE 为 `current' 时只推送当前请求周期。
AFTER 为空或已失效时推送指定范围的快照。"
  ;; 兼容旧版五参数调用，其中第五个参数是 AFTER。
  (when (and (numberp scope) (null after))
    (setq after scope
          scope nil))
  (when-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
    (with-current-buffer buffer
      (let ((client (make-network-process :name "loki-agent-shell-stream"
                                          :buffer nil :host "127.0.0.1" :service port
                                          :family 'ipv4 :nowait t :noquery t :coding 'utf-8-unix
                                          :filter #'loki-assistant-agent-shell-stream--client-input
                                          :sentinel #'loki-assistant-agent-shell-stream--client-status)))
        (process-put client :session session-id)
        (process-put client :token token)
        (process-put client :recent recent)
        (process-put client :scope scope)
        (process-put client :revision after)
        (loki-assistant-agent-shell-stream--attach-client client)
        (loki-assistant-agent-shell-stream--client-status client nil)
        t))))

(with-eval-after-load 'agent-shell
  (advice-add 'agent-shell-restart :around #'loki-assistant-agent-shell-stream--follow-restart)
  (advice-add 'agent-shell-clear-buffer :after #'loki-assistant-agent-shell-stream--clear-attachments)
  (advice-add 'agent-shell--render-streamed-chunk :after
              #'loki-assistant-agent-shell-stream--capture-rendered-attachments))

(defun loki-assistant-agent-shell-stream--submit-with-draft (submit)
  "执行 SUBMIT 并将桌面草稿恢复到提交后的输入区。"
  (save-restriction
    (widen)
    (let* ((start (agent-shell--prompt-input-start))
           (draft (when (and start (< start (point-max)))
                    (buffer-substring start (point-max))))
           (offset (when (and draft (>= (point) start))
                     (- (point) start))))
      (save-excursion
        (when draft (delete-region start (point-max)))
        (unwind-protect
            (funcall submit)
          (when draft
            (goto-char (point-max))
            (insert draft))))
      (when offset
        (goto-char (+ (- (point-max) (length draft)) offset))))))

(defun loki-assistant-agent-shell-stream--finish-init (buffer)
  "在 BUFFER 初始化完成后启动等待中的提交。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (and (eq (agent-shell-status) 'ready)
                 (process-live-p (map-nested-elt agent-shell--state '(:client :process))))
        (loki-assistant-agent-shell-stream--submit-with-draft
         #'agent-shell--prompt-queue-process-next)))))

(defun loki-assistant-agent-shell-stream--queue-during-init (text)
  "将 TEXT 加入当前会话的队列，并在初始化完成后尝试提交。"
  (unless loki-assistant-agent-shell-stream--init-subscription
    (let ((buffer (current-buffer)))
      (setq loki-assistant-agent-shell-stream--init-subscription
            (agent-shell-subscribe-to
             :shell-buffer buffer :event 'init-finished
             :on-event
             (lambda (_event)
               (agent-shell-unsubscribe
                :subscription loki-assistant-agent-shell-stream--init-subscription)
               (setq loki-assistant-agent-shell-stream--init-subscription nil)
               ;; 让初始化处理器先发出已经附带的本机请求。
               (run-at-time 0 nil #'loki-assistant-agent-shell-stream--finish-init buffer))))))
  (agent-shell--prompt-queue-enqueue :prompt text))

(defun loki-assistant-agent-shell-stream--message-uploads (scope ids)
  "解析 SCOPE 的 IDS，任一标识无效时中止此次提交。"
  (mapcar
   (lambda (id)
     (let ((upload (loki-assistant-agent-shell-stream--upload-get id)))
       (unless (and upload (equal scope (loki-assistant-agent-shell-stream--upload-scope upload)))
         (throw 'invalid-upload "invalid"))
       upload))
   (delete-dups ids)))

(defun loki-assistant-agent-shell-stream--append-upload-links (text uploads)
  "在 TEXT 中补齐 UPLOADS 的 Markdown 路径链接。"
  (let ((position 0) paths links)
    (while (string-match loki-assistant-agent-shell-stream--local-link text position)
      (setq position (match-end 0))
      (when-let* ((target (or (match-string 1 text) (match-string 2 text)))
                  (path (ignore-errors
                          (loki-assistant-agent-shell-stream--local-attachment-path target))))
        (push path paths)))
    (dolist (upload uploads)
      (let ((path (loki-assistant-agent-shell-stream--upload-path upload)))
        (unless (member path paths)
          (let ((name (replace-regexp-in-string
                       (rx (any "[]\\"))
                       (lambda (character) (concat "\\" character))
                       (loki-assistant-agent-shell-stream--upload-name upload) t t))
                (encoded (mapconcat #'url-hexify-string (split-string path "/") "/")))
            (push (format "![%s](<%s>)" name encoded) links)))))
    (if links
        (mapconcat #'identity
                   (append (unless (string-blank-p text) (list text)) (nreverse links))
                   "\n\n")
      text)))

(defun loki-assistant-agent-shell-stream--strip-upload-image-links (text uploads)
  "从 TEXT 去除旧手机客户端为 UPLOADS 附加的暂存图片链接。"
  (let ((paths (mapcar #'loki-assistant-agent-shell-stream--upload-path uploads))
        (pattern (rx "![" (* (or (seq "\\" nonl) (not (any "\\]\n"))))
                     "](<" (group (+ (not (any ">\n")))) ">)"))
        (position 0) (offset 0) parts)
    (while (string-match pattern text position)
      (setq position (match-end 0))
      (when (member (loki-assistant-agent-shell-stream--decode-attachment-source
                     (match-string 1 text)) paths)
        (let ((start (match-beginning 0)))
          (when (and (>= (- start offset) 2)
                     (equal (substring text (- start 2) start) "\n\n"))
            (setq start (- start 2)))
          (push (substring text offset start) parts)
          (setq offset position))))
    (apply #'concat (nreverse (cons (substring text offset) parts)))))

(defun loki-assistant-agent-shell-stream--submit-message (buffer text uploads)
  "向 BUFFER 提交含 UPLOADS 的 TEXT，失败时恢复原引用状态。"
  (let ((pending (cl-remove-if #'loki-assistant-agent-shell-stream--upload-referenced uploads))
        (images (seq-filter #'loki-assistant-agent-shell-stream--upload-image-p uploads))
        (files (cl-remove-if #'loki-assistant-agent-shell-stream--upload-image-p uploads))
        archived accepted)
    (unwind-protect
        (progn
          (let* ((body (if images
                           (loki-assistant-agent-shell-stream--strip-upload-image-links text images)
                         text))
                 (image-paths
                  (mapcar (lambda (upload)
                            (let* ((key (loki-assistant-agent-shell-stream--upload-image-key upload))
                                   (saved (loki-assistant-agent-shell-stream--saved-upload-image upload)))
                              (if saved
                                  saved
                                (let ((path (loki-assistant-agent-shell--copy-to-data-dir
                                             (loki-assistant-agent-shell-stream--upload-path upload)
                                             (loki-assistant-agent-shell-stream--upload-name upload))))
                                  (push (cons key path) archived)
                                  (puthash key path loki-assistant-agent-shell-stream--uploads)
                                  (puthash path upload loki-assistant-agent-shell-stream--uploads)
                                  path))))
                          images)))
            (when files
              (setq body (loki-assistant-agent-shell-stream--append-upload-links body files)))
            (when image-paths
              (setq body (concat (unless (string-blank-p body) (concat body "\n\n"))
                                 (agent-shell--get-files-context :files image-paths))))
            (dolist (upload pending)
              (setf (loki-assistant-agent-shell-stream--upload-referenced upload) t))
            (cond
             ((not (if (fboundp 'agent-shell-initialized-p)
                       (agent-shell-initialized-p)
                     (agent-shell-session-id)))
              (loki-assistant-agent-shell-stream--queue-during-init body))
             ((eq (agent-shell-status) 'ready)
              (loki-assistant-agent-shell-stream--submit-with-draft
               (lambda () (agent-shell-insert :text body :submit t :no-focus t :shell-buffer buffer))))
             (t (agent-shell-busy-submit-steer body)))
            (setq accepted "accepted")))
      (unless accepted
        (dolist (upload pending)
          (setf (loki-assistant-agent-shell-stream--upload-referenced upload) nil))
        (dolist (entry archived)
          (remhash (car entry) loki-assistant-agent-shell-stream--uploads)
          (remhash (cdr entry) loki-assistant-agent-shell-stream--uploads)
          (ignore-errors (delete-file (cdr entry))))))))

(defun loki-assistant-agent-shell-send-message (session-id text &optional scope attachments-json)
  "向 SESSION-ID 提交 TEXT 和 SCOPE 的 ATTACHMENTS-JSON。"
  (json-encode
   (list
    (cons 'kind
          (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
              (with-current-buffer buffer
                (if (not (process-live-p (map-nested-elt agent-shell--state '(:client :process))))
                    "unavailable"
                  (catch 'invalid-upload
                    (let* ((ids (and attachments-json
                                     (json-parse-string attachments-json :array-type 'list)))
                           (uploads (loki-assistant-agent-shell-stream--message-uploads scope ids)))
                      (loki-assistant-agent-shell-stream--submit-message buffer text uploads)))))
            "missing")))))

(defun loki-assistant-agent-shell-stream--session-busy-p ()
  "判断当前会话是否有正在执行的任务、排队消息或桌面草稿。"
  (or (not (eq (agent-shell-status) 'ready))
      (agent-shell--active-requests-p agent-shell--state)
      (map-elt agent-shell--state :pending-prompts)
      (save-restriction
        (widen)
        (when-let* ((start (agent-shell--prompt-input-start)))
          (< start (point-max))))
      (when-let* ((viewport (agent-shell-viewport--buffer :shell-buffer (current-buffer) :existing-only t)))
        (with-current-buffer viewport
          (and (derived-mode-p 'agent-shell-viewport-edit-mode)
               (not (string-empty-p (or (agent-shell-viewport--prompt) ""))))))))

(defun loki-assistant-agent-shell-restart-session (session-id)
  "在 Emacs 中重启 SESSION-ID 对应的 Agent Shell，沿用原有会话。"
  (let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id))
         (kind
          (if (not buffer)
              "missing"
            (with-current-buffer buffer
              (let ((provider-id (agent-shell-session-id)))
                (cond
                 ((loki-assistant-agent-shell-stream--session-busy-p)
                  "busy")
                 ((not (and provider-id
                            (or (map-elt agent-shell--state :supports-session-load)
                                (map-elt agent-shell--state :supports-session-resume))))
                  "not_restartable")
                 (t
                  (condition-case nil
                      (save-selected-window
                        (let ((agent-shell-prefer-viewport-interaction nil))
                          (cl-letf (((symbol-function 'y-or-n-p) (lambda (&rest _) nil))
                                    ((symbol-function 'yes-or-no-p) (lambda (&rest _) nil))
                                    ((symbol-function 'agent-shell--display-buffer) #'identity))
                            (agent-shell-restart :session-id provider-id)))
                        "accepted")
                    (user-error "not_restartable")
                    (error "unavailable")))))))))
    (json-encode (list (cons 'kind kind)))))

(defun loki-assistant-agent-shell-clear-buffer (session-id)
  "清空 SESSION-ID 对应的 Agent Shell 历史显示，保留输入区。"
  (let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id))
         (kind
          (if (not buffer)
              "missing"
            (with-current-buffer buffer
              (save-restriction
                (widen)
                (if-let* ((process (get-buffer-process buffer))
                          ((process-live-p process))
                          (prompt (ignore-errors (agent-shell--live-prompt-start))))
                    (let* ((process-position (process-mark process))
                           (original-position (copy-marker process-position)))
                      (unwind-protect
                          (condition-case nil
                              (progn
                                ;; 原生清屏按进程标记所在行截断。将边界移到提示符首行。
                                (set-marker process-position prompt)
                                (agent-shell-clear-buffer)
                                "accepted")
                            (error "unavailable"))
                        (set-marker process-position original-position)
                        (set-marker original-position nil)))
                  "unavailable"))))))
    (json-encode (list (cons 'kind kind)))))

(defun loki-assistant-agent-shell-close-session (session-id)
  "关闭 SESSION-ID 对应的空闲 Agent Shell 缓冲区，保留历史会话。"
  (let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id))
         (kind
          (if (not buffer)
              "missing"
            (condition-case nil
                (with-current-buffer buffer
                  (if (loki-assistant-agent-shell-stream--session-busy-p)
                      "busy"
                    (catch 'loki-assistant-agent-shell-close-confirmation
                      (let ((decline (lambda (&rest _)
                                       (throw 'loki-assistant-agent-shell-close-confirmation "not_closable"))))
                        (cl-letf (((symbol-function 'y-or-n-p) decline)
                                  ((symbol-function 'yes-or-no-p) decline))
                          (if (kill-buffer buffer) "accepted" "not_closable"))))))
              (error "unavailable")))))
    (json-encode (list (cons 'kind kind)))))

(defun loki-assistant-agent-shell-respond-permission (session-id permission-id option-id)
  "以 OPTION-ID 回应 SESSION-ID 中 PERMISSION-ID 的待确认权限请求。"
  (let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id))
         (kind
          (if (not buffer)
              "missing"
            (with-current-buffer buffer
              (let* ((state agent-shell--state)
                     (calls (and state (map-elt state :tool-calls)))
                     (tool-call (and calls (map-elt calls permission-id)))
                     (request-id (map-elt tool-call :permission-request-id))
                     (action (seq-find (lambda (item) (equal option-id (map-elt item :option-id)))
                                       (map-elt tool-call :permission-actions))))
                (cond
                 ((not (and state (process-live-p (map-nested-elt state '(:client :process)))))
                  "unavailable")
                 ((not request-id) "not_found")
                 ((not action) "option_not_found")
                 (t
                  (condition-case nil
                      (progn
                        (agent-shell--send-permission-response
                         :client (map-elt state :client)
                         :request-id request-id
                         :option-id option-id
                         :state state
                         :tool-call-id permission-id
                         :message-text (map-elt action :option))
                        ;; 与本机按钮一致：拒绝后中断本轮，便于重新指挥 Agent。
                        (when (equal (map-elt action :kind) "reject_once")
                          (agent-shell-interrupt t))
                        "accepted")
                    (error "unavailable")))))))))
    (json-encode (list (cons 'kind kind)))))

(defun loki-assistant-agent-shell-stream--form-values (form json)
  "按 FORM 校验 JSON 中的完整回答，并转换为 Agent Shell 的值类型。"
  (condition-case nil
      (let ((input (json-parse-string json :object-type 'hash-table))
            values)
        (maphash
         (lambda (key value)
           (let* ((field (agent-shell-elicitation--field form key))
                  (options (mapcar (lambda (option) (map-elt option :value))
                                   (map-elt field :options))))
             (unless (pcase (map-elt field :type)
                       ('string (stringp value))
                       ('integer (and (numberp value) (= value (truncate value))))
                       ('number (numberp value))
                       ('boolean (memq value '(t :false)))
                       ('single-select (member value options))
                       ('multi-select
                        (and (vectorp value)
                             (seq-every-p (lambda (item) (member item options)) value))))
               (error "表单字段无效"))
             (push (cons key (cond ((vectorp value) (append value nil))
                                   ((eq value :false) nil)
                                   (t value)))
                   values)))
         input)
        (if (agent-shell-elicitation--blocker (cons (cons :values values) form))
            :invalid
          values))
    (error :invalid)))

(defun loki-assistant-agent-shell-respond-form (session-id form-id action values-json)
  "以 ACTION 和 VALUES-JSON 回应 SESSION-ID 中的表单 FORM-ID。"
  (json-encode
   (list
    (cons 'kind
          (if-let* ((buffer (loki-assistant-agent-shell-stream--session-buffer session-id)))
              (with-current-buffer buffer
                (let* ((state agent-shell--state)
                       (entry (loki-assistant-agent-shell-stream--form-entry form-id))
                       (form (cdr entry))
                       (values (and form (equal action "accept")
                                    (loki-assistant-agent-shell-stream--form-values form values-json))))
                  (cond
                   ((not entry) "not_found")
                   ((not (process-live-p (map-nested-elt state '(:client :process)))) "unavailable")
                   ((or (eq values :invalid) (not (member action '("accept" "decline" "cancel"))))
                    "invalid")
                   (t
                    (condition-case nil
                        (progn
                          (when (equal action "accept")
                            (map-put! form :values values))
                          (if (agent-shell-elicitation--respond
                               :state state :id (car entry) :action (intern action))
                              "accepted"
                            "not_found"))
                      (error "unavailable"))))))
            "missing")))))

(defun loki-assistant-agent-shell-stream--attachment-reference-p (source)
  "判断 SOURCE 是否是已提交会话中存在的链接目标。"
  (let* ((local (not (string-match-p "\\`https?://" source)))
         ;; Markdown 渲染会对含有非 ASCII 字符的本地链接做 URL 编码。
         (decoded (and local (loki-assistant-agent-shell-stream--decode-attachment-source source)))
         (targets (list source))
         (target (progn
                   (when (and decoded (not (equal decoded source)))
                     (push decoded targets))
                   (when (and local (not (string-match-p "\\`[[:alpha:]][[:alnum:]+.-]*:" source)))
                     (setq targets (append targets (mapcar (lambda (path) (concat "file:" path)) targets))))
                   (regexp-opt targets)))
         (pattern (concat "\\(?:](" target "\\(?:)\\|[ \t]+[\"']\\)"
                          "\\|](<" target ">\\(?:)\\|[ \t]+[\"']\\)"
                          "\\|\\[\\[" target "\\]\\(?:\\[\\|\\]\\)\\)"))
         (case-fold-search nil)
         (tail ""))
    (cl-some (lambda (block)
               (let* ((chunk (alist-get 'text block))
                      (text (if (equal (alist-get 'kind block) "continuation") (concat tail chunk) chunk)))
                 (setq tail (substring text (max 0 (- (length text) (+ 16 (length source))))))
                 (string-match-p pattern text)))
             (loki-assistant-agent-shell-stream--blocks t))))

(defun loki-assistant-agent-shell-stream--decode-attachment-source (source)
  "按 UTF-8 解码附件 SOURCE 中的百分号转义。"
  (decode-coding-string (url-unhex-string source) 'utf-8))

(defun loki-assistant-agent-shell-stream--public-ipv4-p (address)
  "判断 ADDRESS 是否为公网 IPv4 地址。"
  (when (string-match "^\\([0-9]+\\)\\.\\([0-9]+\\)\\.\\([0-9]+\\)\\.[0-9]+$" address)
    (let ((a (string-to-number (match-string 1 address)))
          (b (string-to-number (match-string 2 address)))
          (c (string-to-number (match-string 3 address))))
      (and (<= 1 a 223) (not (memq a '(10 127)))
           (not (or (and (= a 100) (<= 64 b 127))
                    (and (= a 169) (= b 254))
                    (and (= a 172) (<= 16 b 31))
                    (and (= a 192) (or (= b 168) (and (= b 0) (memq c '(0 2)))))
                    (and (= a 198) (or (memq b '(18 19)) (and (= b 51) (= c 100))))
                    (and (= a 203) (= b 0) (= c 113))))))))

(defun loki-assistant-agent-shell-stream--fetch-image (source)
  "读取 SOURCE 的公网图片，固定 DNS 结果并限制大小。"
  (let* ((url (url-generic-parse-url source))
         (host (url-host url))
         (port (url-port url)))
    (when (and host (string-match-p "^[-.a-zA-Z0-9]+$" host)
               (null (url-user url)) (null (url-password url)) (memq port '(80 443)))
      (when-let* ((address (cl-find-if #'loki-assistant-agent-shell-stream--public-ipv4-p
                                      (mapcar (lambda (address) (format-network-address address t))
                                              (network-lookup-address-info host 'ipv4))))
                  (curl (executable-find "curl")))
        (with-temp-buffer
          (set-buffer-multibyte nil)
          (when (eq 0 (call-process curl nil (list (current-buffer) nil) nil
                                    "-q" "--silent" "--fail" "--ipv4" "--noproxy" "*"
                                    "--proto" "=http,https" "--globoff" "--max-time" "4"
                                    "--max-filesize" (number-to-string loki-assistant-agent-shell-stream--attachment-limit)
                                    "--resolve" (format "%s:%d:%s" host port address) "--" source))
            (buffer-string)))))))

(defun loki-assistant-agent-shell-stream--bounded-file-bytes (file)
  "读取本机 FILE 的字节，超过附件传输上限时返回 nil。"
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert-file-contents-literally file nil 0 (1+ loki-assistant-agent-shell-stream--attachment-limit))
    (when (<= (buffer-size) loki-assistant-agent-shell-stream--attachment-limit)
      (buffer-string))))

(defun loki-assistant-agent-shell-stream--local-attachment-bytes (file)
  "读取本机 FILE，超限的 PNG 和 JPEG 使用符合传输上限的预览。"
  (if (<= (file-attribute-size (file-attributes file))
          loki-assistant-agent-shell-stream--attachment-limit)
      (loki-assistant-agent-shell-stream--bounded-file-bytes file)
    (when-let* ((preview (loki-assistant-agent-shell-stream--resize-attachment file)))
      (unwind-protect
          (loki-assistant-agent-shell-stream--bounded-file-bytes preview)
        (delete-file preview)))))

(defun loki-assistant-agent-shell-stream--resize-attachment (file)
  "为超限的 PNG 或 JPEG 文件 FILE 生成可传输的临时预览。"
  (let ((format (pcase (downcase (or (file-name-extension file) ""))
                  ((or "jpg" "jpeg") "jpeg")
                  ("png" "png"))))
    (when (and format (eq system-type 'darwin) (file-executable-p "/usr/bin/sips"))
      (let ((preview (make-temp-file "loki-agent-image-"))
            ready)
        (unwind-protect
            (when (setq ready
                        (seq-some
                         (lambda (dimension)
                           (and (eq 0 (apply #'call-process "/usr/bin/sips" nil nil nil
                                             "-Z" dimension "-s" "format" format
                                             (append (when (equal format "jpeg") '("-s" "formatOptions" "75"))
                                                     (list file "--out" preview))))
                                (<= 12 (file-attribute-size (file-attributes preview))
                                    loki-assistant-agent-shell-stream--attachment-limit)))
                         '("1600" "1024" "640" "384")))
              preview)
          (unless ready (delete-file preview)))))))

(defun loki-assistant-agent-shell-stream--local-attachment-path (source)
  "解析 SOURCE，返回可读取的本机常规文件路径。"
  (unless (file-remote-p default-directory)
    (let* ((encoded (cond
                     ((string-prefix-p "file://" source)
                      (let ((url (url-generic-parse-url source)))
                        (when (and (member (url-host url) '(nil "" "localhost"))
                                   (null (url-user url)) (null (url-password url)))
                          (url-filename url))))
                     ((string-prefix-p "file:" source) (substring source 5))
                     (t source)))
           (path (and encoded (loki-assistant-agent-shell-stream--decode-attachment-source encoded))))
      (when (and path (not (string-empty-p path)) (not (file-remote-p path))
                 (not (string-match-p "[[:cntrl:]]\\|\\`[[:alpha:]][[:alnum:]+.-]*:" path)))
        (let ((file (expand-file-name path)))
          (when (and (not (file-remote-p file)) (file-regular-p file) (file-readable-p file))
            file))))))

(defun loki-assistant-agent-shell-stream--image-mime (data)
  "按 DATA 的图片签名判断 MIME 类型。"
  (when (>= (length data) 12)
    (cond ((string-prefix-p (unibyte-string 137 80 78 71 13 10 26 10) data) "image/png")
          ((string-prefix-p (unibyte-string 255 216 255) data) "image/jpeg")
          ((or (string-prefix-p "GIF87a" data) (string-prefix-p "GIF89a" data)) "image/gif")
          ((and (string-prefix-p "RIFF" data) (string= (substring data 8 12) "WEBP")) "image/webp"))))

(defun loki-assistant-agent-shell-stream--remote-image-name (source mime)
  "从 SOURCE 取文件名，缺少可用名称时按 MIME 为图片命名。"
  (let* ((url (url-generic-parse-url source))
         (path (car (split-string (or (url-filename url) "") "[?]")))
         (name (loki-assistant-agent-shell-stream--decode-attachment-source (file-name-nondirectory path))))
    (if (or (string-blank-p name) (member name '("." ".."))
            (string-match-p "[/\\\\[:cntrl:]]" name))
        (concat "图片." (string-remove-prefix "image/" mime))
      name)))

(defun loki-assistant-agent-shell-stream--attachment-file-json (name path &optional mime)
  "返回附件 NAME 的本地真实 PATH 和可选的 MIME。"
  (when (and (not (string-match-p "[/\\\\[:cntrl:]]" name))
             (file-regular-p path) (file-readable-p path)
             (<= (file-attribute-size (file-attributes path))
                 loki-assistant-agent-shell-stream--attachment-limit))
    (json-encode
     (list (cons 'name name)
           (cons 'path path)
           (cons 'mime mime)))))

(defun loki-assistant-agent-shell-stream--temporary-attachment-json (name path &optional mime)
  "返回临时附件 NAME 的 PATH 和可选 MIME，并在短期内清理。"
  (run-at-time 60 nil (lambda (file) (ignore-errors (delete-file file))) path)
  (loki-assistant-agent-shell-stream--attachment-file-json name path mime))

(defun loki-assistant-agent-shell-stream--read-captured-attachment (source)
  "返回当前会话保存的 SOURCE 对应的本地文件信息。"
  (ignore-errors
    (if-let* ((upload (loki-assistant-agent-shell-stream--upload-get source)))
        (when (loki-assistant-agent-shell-stream--upload-referenced upload)
          (let ((name (loki-assistant-agent-shell-stream--upload-name upload))
                (mime (loki-assistant-agent-shell-stream--upload-mime upload))
                (path (loki-assistant-agent-shell-stream--upload-path upload)))
            (or (loki-assistant-agent-shell-stream--attachment-file-json name path mime)
                (when-let* ((saved (loki-assistant-agent-shell-stream--saved-upload-image upload)))
                  (loki-assistant-agent-shell-stream--attachment-file-json name saved mime)))))
      (when-let* ((loki-assistant-agent-shell-stream--attachment-files)
                  (file (gethash source loki-assistant-agent-shell-stream--attachment-files)))
        (loki-assistant-agent-shell-stream--attachment-file-json (car file) (cdr file))))))

(defun loki-assistant-agent-shell-read-attachment (session-id source)
  "返回 SESSION-ID 已提交内容中 SOURCE 指向的本地附件文件信息。"
  (when-let* ((buffer (get-buffer session-id))
              ((memq buffer (agent-shell-buffers))))
    (with-current-buffer buffer
      (let* ((prefix loki-assistant-agent-shell-stream--attachment-prefix)
             (bare-prefix (string-remove-prefix "file:" prefix)))
        (cond
         ((string-prefix-p prefix source)
          (loki-assistant-agent-shell-stream--read-captured-attachment source))
         ((string-prefix-p bare-prefix source)
          (loki-assistant-agent-shell-stream--read-captured-attachment (concat "file:" source)))
         ((loki-assistant-agent-shell-stream--attachment-reference-p source)
          (ignore-errors
            (if (string-match-p "\\`https?://" source)
                (when-let* ((data (loki-assistant-agent-shell-stream--fetch-image source))
                            ((<= (length data) loki-assistant-agent-shell-stream--attachment-limit))
                            (mime (loki-assistant-agent-shell-stream--image-mime data))
                            (name (loki-assistant-agent-shell-stream--remote-image-name source mime))
                            (coding-system-for-write 'no-conversion)
                            (path (make-temp-file "loki-agent-image-" nil nil data)))
                  (loki-assistant-agent-shell-stream--temporary-attachment-json name path mime))
              (when-let* ((file (loki-assistant-agent-shell-stream--local-attachment-path source))
                          (name (file-name-nondirectory file))
                          (path (file-truename file)))
                (if (<= (file-attribute-size (file-attributes path))
                        loki-assistant-agent-shell-stream--attachment-limit)
                    (loki-assistant-agent-shell-stream--attachment-file-json name path)
                  (when-let* ((preview (loki-assistant-agent-shell-stream--resize-attachment file)))
                    (loki-assistant-agent-shell-stream--temporary-attachment-json name preview))))))))))))

(provide 'loki-assistant-agent-shell-stream)
;;; loki-assistant-agent-shell-stream.el ends here
