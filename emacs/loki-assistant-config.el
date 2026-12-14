;;; loki-assistant-config.el --- services 配置管理界面 -*- lexical-binding: t; -*-

;;; Commentary:

;; 使用 Customize 同源的 widget 展示服务元数据；业务校验与持久化交给 services。

;;; Code:

(require 'loki-assistant)
(require 'cus-edit)
(require 'crm)
(require 'wid-edit)
(require 'seq)

(defcustom loki-assistant-config-save-timeout 120
  "配置保存等待的最长秒数，包含服务端配置处理器执行时间。
超时后保存结果未知，需要刷新核对，不自动重试。"
  :type 'number
  :group 'loki-assistant)

(cl-defstruct (loki-assistant-config--entry
               (:constructor loki-assistant-config--entry-create))
  module item value source field baseline status busy error result started-at buttons uncertain
  pending accepted monitor-error retry-point retry-button)

(defvar loki-assistant-config--selection-generation nil)
(defvar-local loki-assistant-config--module-id nil)
(defvar-local loki-assistant-config--model nil)
(defvar-local loki-assistant-config--entries nil)
(defvar-local loki-assistant-config--drafts nil)
(defvar-local loki-assistant-config--poll-timer nil)
(defvar-local loki-assistant-config--last-snapshot nil)
(defvar-local loki-assistant-config--generation nil)
(defvar-local loki-assistant-config--loading nil)
(defvar-local loki-assistant-config--saving-all nil)
(defvar-local loki-assistant-config--autosave-timer nil)
(defvar-local loki-assistant-config--autosave-reconcile nil)
(defvar-local loki-assistant-config--message nil)
(defvar-local loki-assistant-config--save-feedback nil)
(defvar-local loki-assistant-config--buttons nil)
(defvar-local loki-assistant-config--wait-timer nil)
(defvar-local loki-assistant-config--type-labels nil)

(defvar loki-assistant-config-mode-map
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map widget-keymap)
    (define-key map (kbd "g") #'loki-assistant-config-refresh)
    (define-key map (kbd "C-c C-c") #'loki-assistant-config-save)
    (define-key map (kbd "q") #'quit-window)
    (define-key map (kbd "C-c C-q") #'quit-window)
    (define-key map (kbd "?") #'describe-mode)
    (define-key map (kbd "C-c ?") #'describe-mode)
    map)
  "配置管理界面的按键。")

(defvar loki-assistant-config--field-keymap
  (let ((map (copy-keymap widget-field-keymap)))
    (define-key map (kbd "RET") #'loki-assistant-config--submit-at-point)
    (define-key map (kbd "<return>") #'loki-assistant-config--submit-at-point)
    (define-key map (kbd "C-c C-c") #'loki-assistant-config-save)
    (define-key map (kbd "C-c C-q") #'quit-window)
    (define-key map (kbd "C-c ?") #'describe-mode)
    map)
  "保留文本输入，并让保存、退出和帮助在字段内也可用。")

(defun loki-assistant-config--mode-line-keys ()
  (let ((editing (widget-field-find (point))))
    (loki-assistant--mode-line-keys
     (concat "TAB/S-TAB 切换  " (if editing "RET 提交" "RET 操作  g 刷新"))
     (when editing "C-c ?"))))

(define-derived-mode loki-assistant-config-mode special-mode "Loki 配置"
  "管理 services 配置。

按 TAB 或 S-TAB 切换控件。在文本字段内按 RET 提交，浏览时按 RET 激活按钮。
在文本字段外按 g 刷新。按 C-c C-q 退出窗口并保留编辑。
按 ? 查看模式帮助。在文本字段内按 C-c ? 打开同一帮助。"
  (setq-local revert-buffer-function
              (lambda (&rest _) (loki-assistant-config-refresh)))
  (setq-local mode-line-process '(:eval (loki-assistant-config--mode-line-keys)))
  ;; widget 自行保护非编辑区域。
  (setq buffer-read-only nil)
  (add-hook 'kill-buffer-hook #'loki-assistant-config--stop-wait-timer nil t)
  (add-hook 'kill-buffer-hook #'loki-assistant-config--stop-poll nil t)
  (add-hook 'kill-buffer-hook #'loki-assistant-config--stop-autosave nil t)
  (add-hook 'kill-buffer-hook #'loki-assistant-config--record-stop nil t))

(defun loki-assistant-config--json (value)
  "将 VALUE 编码为 JSON，保留 false 和 null。"
  (let ((json-null :null) (json-false :false)) (json-encode value)))

(defun loki-assistant-config--field-reference (field)
  "返回 FIELD 的命名类型引用。"
  (let ((type (or (alist-get 'item_type (alist-get 'list field))
                  (alist-get 'data_type field))))
    (when (consp type) (alist-get 'ref type))))

(defun loki-assistant-config--type-definition (modules reference)
  "查找 MODULES 中 REFERENCE 的命名类型定义。"
  (pcase (split-string (or reference "") "\\.")
    (`(,module ,type)
     (when-let* ((model (seq-find (lambda (model) (equal (alist-get 'id model) module)) modules)))
       (alist-get (intern type) (alist-get 'types model))))))

(defun loki-assistant-config--candidate-labels (options selected)
  "从 OPTIONS 生成候选显示值和键，保留 SELECTED 中已有的键。"
  (let ((choices (mapcar (lambda (option)
                           (let ((key (alist-get 'key option))
                                 (label (alist-get 'label option)))
                             (cons (string-replace "," "，" (string-trim label)) key)))
                         (append options nil)))
        (counts (make-hash-table :test #'equal)))
    (dolist (key (append selected nil))
      (unless (rassoc key choices) (push (cons key key) choices)))
    (dolist (choice choices)
      (cl-incf (gethash (downcase (car choice)) counts 0)))
    (mapcar (lambda (choice)
              (if (> (gethash (downcase (car choice)) counts) 1)
                  (cons (format "%s [%s]" (car choice) (cdr choice)) (cdr choice))
                choice))
            choices)))

(defun loki-assistant-config--enum-choices (definition)
  "读取 DEFINITION 声明的枚举候选。"
  (mapcar (lambda (value) (cons value value)) (append (alist-get 'enum definition) nil)))

(defun loki-assistant-config--type-choices (model reference selected callback)
  "从 MODEL 读取 REFERENCE 的候选，并在 CALLBACK 中处理。"
  (let* ((parts (split-string (or reference "") "\\."))
         (module (car parts))
         (definition (loki-assistant-config--type-definition (list model) reference)))
    (cond
     ((alist-get 'reference definition)
      (loki-assistant-request
       "GET" (format "/config/options/%s/%s"
                     (url-hexify-string module) (url-hexify-string (cadr parts)))
       :callback
       (lambda (response)
         (if (plist-get response :ok)
             (funcall callback
                      (loki-assistant-config--candidate-labels
                       (alist-get 'options (plist-get response :data)) selected))
           (message "%s" (loki-assistant-config--error response))))))
     (definition (funcall callback (loki-assistant-config--enum-choices definition)))
     ((and (= (length parts) 2) (not (equal module (alist-get 'id model))))
      (loki-assistant-request
       "GET" (concat "/meta/" (url-hexify-string module))
       :callback (lambda (response)
                   (let ((target (plist-get response :data)))
                     (if (and (plist-get response :ok) (equal module (alist-get 'id target)))
                         (loki-assistant-config--type-choices target reference selected callback)
                       (message "无法读取配置类型 %s" reference))))))
     (t (message "未找到配置类型 %s" reference)))))

(defun loki-assistant-config--read-candidates (label choices selected)
  "显示 LABEL 的候选 CHOICES，并预填 SELECTED 对应的名称。"
  (let* ((crm-separator "[ \t]*,[ \t]*")
         (completion-ignore-case t)
         (completion-styles (append completion-styles '(substring)))
         (completion-in-region-function #'completion--in-region)
         (initial (mapconcat (lambda (value) (car (rassoc value choices))) selected ", "))
         (candidates (if choices (mapconcat #'car choices "、") "当前无候选"))
         (prompt (format "%s候选　%s\n%s（TAB 补全，逗号多选，留空不限）：" label candidates label))
         (keymap (make-sparse-keymap))
         input)
    (set-keymap-parent keymap minibuffer-local-map)
    (define-key keymap (kbd "TAB") #'crm-complete)
    (define-key keymap (kbd "<tab>") #'crm-complete)
    (setq input
          (minibuffer-with-setup-hook
              (lambda () (setq-local minibuffer-completion-table choices))
            (read-from-minibuffer prompt initial keymap)))
    (vconcat
     (delete-dups
      (mapcar (lambda (choice)
                (or (cdr (or (assoc choice choices) (assoc-string choice choices t)))
                    (user-error "无效的%s候选：%s" label choice)))
              (split-string input crm-separator t "[ \t]+"))))))

(defun loki-assistant-config--data-type (metadata)
  "读取 METADATA 的类型名称。"
  (let ((type (alist-get 'data_type metadata)))
    (cond ((and (consp type) (assq 'password type)) "password")
          ((and (consp type) (assq 'ref type)) "string")
          (t type))))

(defun loki-assistant-config--structure-metadata (item)
  "返回 ITEM 声明的结构元数据。"
  (let ((type (loki-assistant-config--data-type item))
        (structure (alist-get 'structure item)))
    (when (and (consp structure)
               (or (equal type "structure")
                   (and (equal type "list")
                        (equal (alist-get 'item_type (alist-get 'list item)) "structure"))))
      structure)))

(defun loki-assistant-config--display-value (item value)
  "将 ITEM 的 JSON VALUE 转为控件值。"
  (pcase (loki-assistant-config--data-type item)
    ("boolean" (eq value t))
    ("password" "")
    ((or "string" "file_path" "executable") (if (stringp value) value ""))
    (_ (if (eq value :null) "" (loki-assistant-config--json value)))))

(defface loki-assistant-config-invalid-field
  '((((background dark)) :inherit widget-field :background "#56242c")
    (t :inherit widget-field :background "#ffd6db"))
  "输入格式有误时的字段背景。"
  :group 'loki-assistant)

(defun loki-assistant-config--json-input-p (item value)
  "判断 ITEM 中的 VALUE 是否按 JSON 编辑。"
  (let ((type (loki-assistant-config--data-type item)))
    (if (equal type "password")
        (or (string-prefix-p "{" value) (string-prefix-p "\"" value))
      (not (member type '(nil "boolean" "string" "key" "file_path" "executable" "password_reference"))))))

(defun loki-assistant-config--parse-input (item value)
  "读取 ITEM 的 VALUE，无法解析的 JSON 按原字符串提交。"
  (if (and (not (string-empty-p value))
           (loki-assistant-config--json-input-p item value))
      (condition-case nil
          (json-parse-string value :object-type 'hash-table :array-type 'array
                             :null-object :null :false-object :false)
        ((json-parse-error json-end-of-file) value))
    value))

(defun loki-assistant-config--input-face (item value)
  "按 ITEM 的本地格式规则为字符串 VALUE 选择输入框背景。"
  (let* ((checker (alist-get 'checker item))
         (pattern (and (consp checker) (alist-get 'emacs_pattern checker)))
         (case-fold-search nil))
    (if (and (stringp value)
             (if (string-empty-p value)
                 (eq (alist-get 'required item) t)
               (or (and (stringp pattern)
                        (not (condition-case nil
                                 (string-match-p pattern value)
                               (invalid-regexp t))))
                   (and (loki-assistant-config--json-input-p item value)
                        (condition-case nil
                            (progn (json-parse-string value) nil)
                          (json-parse-error t))))))
        'loki-assistant-config-invalid-field
      'widget-field)))

(defun loki-assistant-config--mark-field (widget item)
  "更新 WIDGET 的格式提示，不修改其值。"
  (let ((face (loki-assistant-config--input-face item (widget-value widget)))
        (overlay (widget-get widget :field-overlay)))
    (widget-put widget :value-face face)
    (when (overlayp overlay)
      (overlay-put overlay 'face face))))

(defun loki-assistant-config--value (entry)
  "读取 ENTRY 的控件值，业务校验由 services 执行。"
  (let ((value (widget-value (loki-assistant-config--entry-field entry)))
        (item (loki-assistant-config--entry-item entry)))
    (if (equal (loki-assistant-config--data-type item) "boolean")
        (if value t :false)
      (loki-assistant-config--parse-input item value))))

(defun loki-assistant-config--dirty-p (entry)
  "ENTRY 是否有未保存的输入。"
  (not (equal (widget-value (loki-assistant-config--entry-field entry))
              (loki-assistant-config--entry-baseline entry))))

(defun loki-assistant-config--set-widget-text (widget text &optional face)
  "设置 WIDGET 的 TEXT，并为其内容应用 FACE。
`item' widget 通过 `princ' 重绘值，会丢失字符串上的文本属性，因此
这里在 widget 重绘完成后直接给内容区域加 face。"
  (when widget
    (widget-value-set widget text)
    (let ((from (widget-get widget :from))
          (to (widget-get widget :to)))
      (when (and (markerp from) (markerp to))
        (with-silent-modifications
          (remove-text-properties from to '(face nil))
          (when face
            (add-text-properties from to (list 'face face))))))))

(defun loki-assistant-config--status (entry)
  "重绘 ENTRY 的执行过程、结果和配置来源。"
  (let (text face)
    (cond
     ((loki-assistant-config--entry-busy entry)
      (setq text
            (format "%s（已等待 %d 秒）"
                    "正在执行并保存，请稍候…"
                    (max 0 (floor (- (float-time)
                                     (loki-assistant-config--entry-started-at entry)))))
            face 'warning))
     ((loki-assistant-config--entry-error entry)
      (setq text (loki-assistant-config--entry-error entry) face 'error))
     ((loki-assistant-config--entry-result entry)
      (setq text (loki-assistant-config--entry-result entry) face 'success))
     ((loki-assistant-config--dirty-p entry)
      (setq text "已修改，尚未保存" face 'custom-modified))
     ((equal (loki-assistant-config--entry-source entry) "default")
      (setq text "默认值" face 'shadow))
     ((equal (loki-assistant-config--entry-source entry) "user")
      (setq text "用户设置，已保存"))
     (t (setq text "未设置")))
    (when (loki-assistant-config--entry-monitor-error entry)
      (setq text (concat text " · " (loki-assistant-config--entry-monitor-error entry))
            face 'error))
    (when (or (loki-assistant-config--entry-pending entry)
              (loki-assistant-config--dirty-p entry))
      (let* ((item (loki-assistant-config--entry-item entry))
             (before (loki-assistant-config--entry-accepted entry))
             (after (widget-value (loki-assistant-config--entry-field entry))))
        (unless (equal (loki-assistant-config--data-type item) "password")
          (setq text (format "%s → %s · %s"
                             (if (eq before :null) "未设置"
                               (loki-assistant-config--display-value item before))
                             (if (equal (loki-assistant-config--data-type item) "boolean")
                                 (if after "开启" "关闭") after)
                             text)))))
    (when (and (loki-assistant-config--entry-pending entry)
               (not (loki-assistant-config--entry-busy entry)))
      (setq text (concat (if (loki-assistant-config--entry-monitor-error entry)
                             "处理失败 · " "待确认 · ") text)))
    (loki-assistant-config--set-widget-text
     (loki-assistant-config--entry-status entry) text face)))

(defun loki-assistant-config--edited (entry)
  "ENTRY 发生编辑时清除上次结果，保留执行中和结果未知状态。"
  (unless (or (loki-assistant-config--entry-busy entry)
              (loki-assistant-config--entry-uncertain entry))
    (setf (loki-assistant-config--entry-error entry) nil
          (loki-assistant-config--entry-result entry) nil))
  (loki-assistant-config--mark-field (loki-assistant-config--entry-field entry)
                                      (loki-assistant-config--entry-item entry))
  (loki-assistant-config--status entry))

(defun loki-assistant-config--stop-autosave ()
  "取消当前配置页的自动提交定时器。"
  (when (timerp loki-assistant-config--autosave-timer)
    (cancel-timer loki-assistant-config--autosave-timer))
  (setq loki-assistant-config--autosave-timer nil))

(defun loki-assistant-config--submit-at-point ()
  "提交当前表单或当前模块的修改。"
  (interactive)
  (if-let* ((field (widget-field-find (point)))
            (submit (widget-get field :loki-submit)))
      (funcall submit)
    (loki-assistant-config--queue-save 0)))

(defun loki-assistant-config--queue-save (delay)
  "在 DELAY 秒后提交当前模块已确认的修改。"
  (when loki-assistant-config--module-id
    (loki-assistant-config--stop-autosave)
    (setq loki-assistant-config--autosave-timer
          (run-at-time delay nil #'loki-assistant-config--autosave (current-buffer)))))

(defun loki-assistant-config--autosave (buffer)
  "提交 BUFFER 的修改，连接中断后先核对服务端快照。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq loki-assistant-config--autosave-timer nil)
      (cond
       ((or loki-assistant-config--loading loki-assistant-config--saving-all
            (loki-assistant-config--busy-p)
            (cl-some #'loki-assistant-config--record-section-saving
                     loki-assistant-config--record-sections)
            (active-minibuffer-window))
        (loki-assistant-config--queue-save 0.5))
       (t
        (condition-case err
            (if loki-assistant-config--autosave-reconcile
                (loki-assistant-config--reload-model 'autosave)
              (let ((password
                     (seq-find (lambda (entry)
                                 (and (loki-assistant-config--dirty-p entry)
                                      (equal (loki-assistant-config--data-type
                                              (loki-assistant-config--entry-item entry))
                                             "password")))
                               loki-assistant-config--entries)))
                (if password
                    (loki-assistant-config--submit
                     password (lambda (ok) (when ok (loki-assistant-config--queue-save 0))))
                  (loki-assistant-config-save t))))
          (error
           (loki-assistant-config--set-widget-text
            loki-assistant-config--message (error-message-string err) 'error))))))))

(defun loki-assistant-config--button (label action)
  "创建并返回 LABEL 按钮，激活时调用 ACTION。"
  (let ((button (widget-create 'push-button :notify (lambda (&rest _) (funcall action)) label)))
    (widget-insert " ")
    button))

(defun loki-assistant-config--password-path (module key &optional instance)
  "返回 MODULE 中 KEY 的本机密码操作路径，INSTANCE 非空时入 instances 子路径。"
  (concat "/config/password/" (url-hexify-string module) "/" (url-hexify-string key)
          (when instance
            (concat "/instances/" (url-hexify-string instance)))))

(defun loki-assistant-config--password-button (module key &optional instance field)
  "创建显示 MODULE 中 KEY 的 INSTANCE、FIELD 密码的按钮。"
  (let ((start (point)) overlay)
    (prog1
        (loki-assistant-config--button
         "查看/隐藏密码"
         (lambda ()
           (cond
            ((overlay-get overlay 'after-string)
             (overlay-put overlay 'after-string nil))
            ((not (overlay-get overlay 'loki-password-loading))
             (overlay-put overlay 'loki-password-loading t)
             (loki-assistant-request
              'get (loki-assistant-config--password-path module key instance)
              :params (when field (list (cons "field" field)))
              :callback
              (lambda (response)
                (when (overlay-buffer overlay)
                  (overlay-put overlay 'loki-password-loading nil)
                  (let* ((data (plist-get response :data))
                         (value (and (listp data) (alist-get 'value data))))
                    (if (and (plist-get response :ok) (stringp value))
                        (overlay-put overlay 'after-string
                                     (propertize (concat "  " value " ") 'face 'fixed-pitch))
                      (message "%s" (loki-assistant-config--error response)))))))))))
      (setq overlay (make-overlay start (point)))
      (overlay-put overlay 'evaporate t))))

(defun loki-assistant-config--busy-p ()
  "当前是否有配置项在执行。"
  (cl-some #'loki-assistant-config--entry-busy loki-assistant-config--entries))

(defun loki-assistant-config--sync-controls ()
  "根据执行和批量状态启用或禁用操作按钮，输入控件继续可编辑。"
  (let ((busy (or loki-assistant-config--loading loki-assistant-config--saving-all
                  (loki-assistant-config--busy-p))))
    (dolist (button loki-assistant-config--buttons)
      (let ((disabled (or busy
                          (and (widget-get button :loki-save-all)
                               (cl-some #'loki-assistant-config--entry-uncertain
                                        loki-assistant-config--entries)))))
        (unless (eq (not (null disabled)) (not (null (widget-get button :inactive))))
          (widget-apply button (if disabled :deactivate :activate)))))
    (dolist (entry loki-assistant-config--entries)
      (let ((disabled (or loki-assistant-config--saving-all
                          (loki-assistant-config--entry-busy entry)
                          (loki-assistant-config--entry-uncertain entry))))
        (dolist (button (loki-assistant-config--entry-buttons entry))
          (unless (eq (not (null disabled)) (not (null (widget-get button :inactive))))
            (widget-apply button (if disabled :deactivate :activate))))))))

(defun loki-assistant-config--stop-wait-timer ()
  "停止当前配置 buffer 的等待显示计时器。"
  (when loki-assistant-config--wait-timer
    (cancel-timer loki-assistant-config--wait-timer)
    (setq loki-assistant-config--wait-timer nil)))

(defun loki-assistant-config--show-wait ()
  "重绘等待时长和批量保存进度，不改变输入或请求状态。"
  (let ((busy (cl-remove-if-not #'loki-assistant-config--entry-busy
                                loki-assistant-config--entries)))
    (dolist (entry busy) (loki-assistant-config--status entry))
    (when (and busy loki-assistant-config--message)
      (widget-value-set
       loki-assistant-config--message
       (format "%s%s；请等待执行结果，可继续编辑。"
               (if loki-assistant-config--saving-all
                   (format "正在保存 %d/%d 项：" (1+ loki-assistant-config--batch-done)
                           loki-assistant-config--batch-total)
                 "正在处理：")
               (mapconcat (lambda (entry) (alist-get 'name (loki-assistant-config--entry-item entry)))
                          busy "、"))))))

(defun loki-assistant-config--begin (entry phase)
  "将 ENTRY 置为 PHASE 等待阶段，启动时长显示。"
  (setf (loki-assistant-config--entry-busy entry) phase
        (loki-assistant-config--entry-started-at entry) (float-time)
        (loki-assistant-config--entry-error entry) nil
        (loki-assistant-config--entry-result entry) nil)
  (unless loki-assistant-config--wait-timer
    (let ((buffer (current-buffer)) (generation loki-assistant-config--generation) timer)
      (setq timer
            (run-at-time
             1 1
             (lambda ()
               (if (and (buffer-live-p buffer)
                        (with-current-buffer buffer
                          (and (eq generation loki-assistant-config--generation)
                               (loki-assistant-config--busy-p))))
                   (with-current-buffer buffer (loki-assistant-config--show-wait))
                 (cancel-timer timer)))))
      (setq loki-assistant-config--wait-timer timer)))
  (loki-assistant-config--show-wait)
  (loki-assistant-config--sync-controls))

(defun loki-assistant-config--render-entry (module item values)
  "为 MODULE 的 ITEM 创建控件，VALUES 为生效配置。"
  (let* ((key (alist-get 'key item))
         (stored (alist-get (intern key) values))
         (accepted (if stored (alist-get 'value stored) :null))
         (draft (car (alist-get 'pending stored)))
         (value (if draft (alist-get 'value draft) accepted))
         (type (loki-assistant-config--data-type item))
         (entry (loki-assistant-config--entry-create
                 :module module :item item :value value :source (alist-get 'source stored)
                 :accepted accepted :pending (and draft t)
                 :monitor-error (alist-get 'message (alist-get 'error draft))))
         (initial (loki-assistant-config--display-value item value)))
    (widget-insert (propertize (concat (alist-get 'name item) ": ") 'face 'bold))
    (setf (loki-assistant-config--entry-field entry)
          (widget-create
           (if (equal type "boolean") 'checkbox 'editable-field)
           :keymap (if (equal type "boolean") (widget-get '(checkbox) :keymap)
                     loki-assistant-config--field-keymap)
           :value initial :size (unless (equal type "boolean") 54)
           :secret (when (equal type "password") ?*)
           :value-face (loki-assistant-config--input-face item initial)
           :format (if (equal type "boolean") "%[%v%]" "%v")
           :notify (lambda (&rest _)
                     (loki-assistant-config--edited entry)
                     (when (equal type "boolean") (loki-assistant-config--queue-save 0)))))
    (setf (loki-assistant-config--entry-baseline entry) initial)
    (when (equal type "password")
      (widget-insert " ")
      (loki-assistant-config--password-button module key))
    (when (member type '("file_path" "executable"))
      (widget-insert " ")
      (push (loki-assistant-config--button
             "选择文件…" (lambda () (loki-assistant-config--choose-file entry)))
            (loki-assistant-config--entry-buttons entry)))
    (widget-insert "\n    ")
    (dolist (button
             (list
              (loki-assistant-config--button
               "保存" (lambda () (loki-assistant-config--submit entry)))
              (loki-assistant-config--button
               "撤销编辑"
               (lambda ()
                 (when (or loki-assistant-config--saving-all
                           (loki-assistant-config--entry-busy entry)
                           (loki-assistant-config--entry-uncertain entry))
                   (user-error "请先等待执行完成或刷新核对保存结果"))
                 (widget-value-set (loki-assistant-config--entry-field entry)
                                   (loki-assistant-config--entry-baseline entry))
                 (loki-assistant-config--edited entry)))))
      (push button (loki-assistant-config--entry-buttons entry)))
    (setf (loki-assistant-config--entry-status entry)
          (widget-create 'item :format "%v" "未设置"))
    (setf (loki-assistant-config--entry-retry-point entry) (copy-marker (point)))
    (widget-insert "\n")
    (let ((description (alist-get 'description item)))
      (unless (or (null description) (string-empty-p description))
        (widget-insert (concat "    " description "\n"))))
    (widget-insert "\n")
    (push entry loki-assistant-config--entries)
    (loki-assistant-config--entry-sync-retry entry)
    (loki-assistant-config--status entry)))

(defun loki-assistant-config--render-read-only-entry (module item values)
  "显示 MODULE 中只读的 ITEM 及其生效值 VALUES。"
  (let* ((stored (alist-get (intern (alist-get 'key item)) values))
         (value (alist-get 'value stored)))
    (widget-insert (propertize (concat (alist-get 'name item) "：") 'face 'bold)
                   (cond ((member value '(nil :null "")) "未设置")
                         ((equal (loki-assistant-config--data-type item) "password")
                          (if (eq value :false) "未设置" "已保存"))
                         (t (format "%s" value)))
                   "  只读 ")
    (when (equal (loki-assistant-config--data-type item) "password")
      (loki-assistant-config--password-button module (alist-get 'key item)))
    (widget-insert "\n")
    (when-let* ((description (alist-get 'description item)))
      (unless (string-empty-p description)
        (widget-insert "    " description "\n")))
    (widget-insert "\n")))

(defun loki-assistant-config--choose-file (entry)
  "为 ENTRY 选择文件或目录，程序有效性由服务端检查。"
  (when (or loki-assistant-config--saving-all
            (loki-assistant-config--entry-busy entry)
            (loki-assistant-config--entry-uncertain entry))
    (user-error "请先等待执行完成或刷新核对保存结果"))
  (let* ((item (loki-assistant-config--entry-item entry))
         (file-path (alist-get 'file_path item))
         (executable (alist-get 'executable item))
         (directory (and (listp file-path) (eq (alist-get 'directory file-path) t)))
         (current (widget-value (loki-assistant-config--entry-field entry)))
         (suggested (and (listp executable) (alist-get 'search_paths executable)))
         (start (or (and (file-name-absolute-p current)
                         (file-directory-p (file-name-directory current))
                         (file-name-directory current))
                    (and (sequencep suggested) (cl-find-if #'file-directory-p suggested))
                    default-directory))
         (selected (if directory (read-directory-name "选择目录：" start)
                     (read-file-name "选择文件（可进入 .app 包）：" start))))
    (widget-value-set (loki-assistant-config--entry-field entry)
                      (expand-file-name selected))
    (loki-assistant-config--edited entry)
    (loki-assistant-config--queue-save 0)))

(defun loki-assistant-config--clear ()
  "移除当前 buffer 的旧控件。"
  (loki-assistant-config--stop-wait-timer)
  (when loki-assistant-config--entries
    (setq loki-assistant-config--drafts
          (cl-loop for entry in loki-assistant-config--entries
                   when (loki-assistant-config--dirty-p entry)
                   collect (cons (alist-get 'key (loki-assistant-config--entry-item entry))
                                 (widget-value (loki-assistant-config--entry-field entry))))))
  (loki-assistant-config--record-detach)
  (let ((inhibit-read-only t))
    (mapc #'widget-delete widget-field-list)
    (mapc #'delete-overlay (overlays-in (point-min) (point-max)))
    (erase-buffer)
    (setq widget-field-list nil widget-field-new nil
          loki-assistant-config--entries nil loki-assistant-config--buttons nil)))

(defun loki-assistant-config--render (module values &optional error-text)
  "显示 MODULE 的配置 VALUES，或 ERROR-TEXT。"
  (when module (setq loki-assistant-config--model module))
  (loki-assistant-config--clear)
  (setq loki-assistant-config--type-labels (make-hash-table :test #'equal))
  (widget-insert
   (propertize (format "Loki Assistant 配置 · %s\n\n"
                       (or (alist-get 'name module) loki-assistant-config--module-id))
               'face 'custom-group-tag))
  (push (loki-assistant-config--button "刷新 / 重试" #'loki-assistant-config-refresh)
        loki-assistant-config--buttons)
  (unless error-text
    (let ((button (loki-assistant-config--button "保存本模块修改" #'loki-assistant-config-save)))
      (widget-put button :loki-save-all t)
      (push button loki-assistant-config--buttons)))
  (widget-insert "\n\n")
  (setq loki-assistant-config--message (widget-create 'item :format "%v\n\n" "就绪"))
  (when (and loki-assistant-config--save-feedback (not error-text))
    (loki-assistant-config--set-widget-text
     loki-assistant-config--message loki-assistant-config--save-feedback 'success))
  (setq loki-assistant-config--save-feedback nil)
  (if error-text
      (loki-assistant-config--set-widget-text loki-assistant-config--message error-text 'error)
    (let ((id (alist-get 'id module))
          (description (alist-get 'description module)))
      (when (and (stringp description) (not (string-empty-p description)))
        (widget-insert description "\n\n"))
      (dolist (item (append (alist-get 'items module) nil))
        (cond
         ((loki-assistant-config--structure-metadata item)
          (loki-assistant-config--record-insert id item values module))
         ((eq (alist-get 'read_only item) t)
          (loki-assistant-config--render-read-only-entry id item values))
         (t (loki-assistant-config--render-entry id item values))))))
  (setq loki-assistant-config--entries (nreverse loki-assistant-config--entries))
  (widget-setup)
  (dolist (entry loki-assistant-config--entries)
    (when-let* ((draft (assoc (alist-get 'key (loki-assistant-config--entry-item entry))
                             loki-assistant-config--drafts)))
      (widget-value-set (loki-assistant-config--entry-field entry) (cdr draft))
      (loki-assistant-config--edited entry)))
  (unless error-text (setq loki-assistant-config--drafts nil))
  (set-buffer-modified-p nil)
  (goto-char (point-min)))

(defun loki-assistant-config--with-current (buffer generation action)
  "BUFFER 仍有效且 GENERATION 未过期时执行 ACTION。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (eq generation loki-assistant-config--generation) (funcall action)))))

(defun loki-assistant-config--error (response)
  "从 RESPONSE 取错误说明。"
  (or (plist-get response :error-message) "services 返回了无效的配置响应"))

(defun loki-assistant-config--valid-value-p (value)
  "VALUE 是否包含有效的值来源包装。"
  (and (listp value) (assq 'value value)
       (member (alist-get 'source value) '("user" "default"))))

(defun loki-assistant-config--modules (response)
  "从 RESPONSE 读取具有配置项的模块。"
  (unless (plist-get response :ok) (error "%s" (loki-assistant-config--error response)))
  (let ((modules (alist-get 'modules (plist-get response :data))))
    (unless (vectorp modules) (error "配置元数据缺少 modules 数组"))
    (seq-filter
     (lambda (module)
       (and (stringp (alist-get 'id module))
            (stringp (alist-get 'name module))
            (vectorp (alist-get 'items module))
            (not (seq-empty-p (alist-get 'items module)))))
     (append modules nil))))

(defun loki-assistant-config--read-values (response id)
  "从 RESPONSE 读取模块 ID 的生效值和待确认变更。"
  (unless (plist-get response :ok) (error "%s" (loki-assistant-config--error response)))
  (let* ((body (plist-get response :data))
         (values (copy-tree (alist-get 'values body))))
    (unless (and (equal (alist-get 'module_id body) id)
                 (assq 'values body) (listp values)
                 (cl-every (lambda (entry)
                             (loki-assistant-config--valid-value-p (cdr entry)))
                           values))
      (error "services 返回了无效的模块配置"))
    values))

(defun loki-assistant-config--merge-editing (module values response)
  "按 MODULE 的元数据，将 RESPONSE 的候选配置和监控状态合入 VALUES。"
  (let ((body (plist-get response :data)))
    (unless (and (plist-get response :ok)
                 (equal (alist-get 'module_id body) (alist-get 'id module))
                 (assq 'data body) (assq 'monitor_states body))
      (error "%s" (or (plist-get response :error-message) "配置编辑快照无效")))
    (dolist (item (append (alist-get 'items module) nil))
      (let* ((key (intern (alist-get 'key item)))
             (raw (alist-get key (alist-get 'data body) :null))
             (stored (or (alist-get key values) (list '(value . :null))))
             (current (alist-get 'value stored))
             (structure (loki-assistant-config--structure-metadata item))
             (id-field (alist-get 'id_field structure))
             (id-key (when (stringp id-field) (intern id-field)))
             (states (seq-filter (lambda (state)
                                   (or (equal (alist-get 'item state) (symbol-name key))
                                       (seq-contains-p (alist-get 'related_items state) (symbol-name key))))
                                 (alist-get 'monitor_states body)))
             pending)
        (cond
         (structure
          (dolist (state states)
            (let* ((id (alist-get 'instance state))
                   (candidate (loki-assistant-config--record-field "candidate_instance" state))
                   (record (if id-key
                               (and (vectorp raw)
                                    (seq-find (lambda (row) (equal (alist-get id-key row) (or candidate id))) raw))
                             (when (consp raw) raw)))
                   (accepted (if id-key
                                 (and (vectorp current)
                                      (seq-find (lambda (row) (equal (alist-get id-key row) id)) current))
                               (when (consp current) current))))
              (when record
                (push `((key . ,id) (value . ,record) (accepted . ,accepted)
                        (changed . ,(cl-loop for field in (append (alist-get 'fields structure) nil)
                                             for name = (intern (alist-get 'key field))
                                             unless (equal (alist-get name accepted) (alist-get name record))
                                             collect name))
                        (status . ,(alist-get 'status state))
                        (operation . ,(if (seq-contains-p (alist-get 'removed_items state)
                                                          (symbol-name key))
                                          "delete"
                                        (alist-get 'record_operation state)))
                        (error . ,(alist-get 'error state))) pending)))))
         ((and (alist-get 'monitor item) states)
          (let ((state (car states)))
            (push `((value . ,(if (seq-contains-p (alist-get 'removed_items state)
                                                      (symbol-name key))
                                      :null
                                    raw))
                    (accepted . ,current)
                    (status . ,(alist-get 'status state))
                    (error . ,(alist-get 'error state))) pending))))
        (when pending
          (setf (alist-get 'pending stored) pending
                (alist-get key values) stored))))
    values))

(defun loki-assistant-config--stop-poll ()
  "停止当前配置页的处理状态查询。"
  (when (timerp loki-assistant-config--poll-timer)
    (cancel-timer loki-assistant-config--poll-timer))
  (setq loki-assistant-config--poll-timer nil))

(defun loki-assistant-config--poll (buffer module)
  "在 BUFFER 可见且空闲时读取 MODULE 的状态。"
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (and (get-buffer-window buffer t)
                 (not loki-assistant-config--loading)
                 (not loki-assistant-config--saving-all)
                 (not (loki-assistant-config--busy-p))
                 (not (cl-some #'loki-assistant-config--record-section-saving
                               loki-assistant-config--record-sections)))
        (setq loki-assistant-config--loading t)
        (loki-assistant-config--load-data module buffer loki-assistant-config--generation t)))))

(defun loki-assistant-config--finish-load (module values &optional error-text quiet)
  "结束读取并更新 MODULE 的 VALUES。QUIET 表示定时查询。"
  (setq loki-assistant-config--loading nil)
  (when (eq quiet 'autosave)
    (cond
     (error-text
      (setq loki-assistant-config--autosave-reconcile t)
      (loki-assistant-config--set-widget-text
       loki-assistant-config--message "等待服务恢复并核对配置…" 'warning)
      (loki-assistant-config--queue-save 3))
     (loki-assistant-config--autosave-reconcile
      (setq loki-assistant-config--autosave-reconcile nil)
      (loki-assistant-config--queue-save 0))))
  (unless (and quiet (or error-text
                        (and (eq quiet t) (equal values loki-assistant-config--last-snapshot))))
    (let ((position (point)))
      (loki-assistant-config--render module values error-text)
      (when quiet (goto-char (min position (point-max)))))
    (setq loki-assistant-config--last-snapshot values)
    (loki-assistant-config--stop-poll)
    (when (seq-some (lambda (entry)
                      (seq-some (lambda (state)
                                  (member (alist-get 'status state) '("pending" "processing")))
                                (alist-get 'pending (cdr entry))))
                    values)
      (setq loki-assistant-config--poll-timer
            (run-with-timer 2 2 #'loki-assistant-config--poll (current-buffer) module)))))

(defun loki-assistant-config--load-data (module buffer generation &optional quiet)
  "为 BUFFER 的 GENERATION 读取 MODULE 的生效值与编辑快照。"
  (let ((id (alist-get 'id module)))
    (loki-assistant-request
     'get (concat "/data/" (url-hexify-string id))
     :callback
     (lambda (response)
       (loki-assistant-config--with-current
        buffer generation
        (lambda ()
          (condition-case err
              (let ((values (loki-assistant-config--read-values response id)))
                (loki-assistant-request
                 'get (concat "/editing/" (url-hexify-string id))
                 :callback
                 (lambda (editing)
                   (loki-assistant-config--with-current
                    buffer generation
                    (lambda ()
                      (condition-case error
                          (loki-assistant-config--finish-load
                           module (loki-assistant-config--merge-editing module values editing) nil quiet)
                        (error
                         (loki-assistant-config--finish-load module nil (error-message-string error) quiet))))))))
            (error
             (loki-assistant-config--finish-load module nil (error-message-string err) quiet)))))))))

(defun loki-assistant-config--load (&optional module)
  "异步读取当前模块。可复用选择器已获取的 MODULE 元数据。"
  (let* ((id loki-assistant-config--module-id)
         (buffer (current-buffer))
         (generation (setq loki-assistant-config--generation (list nil))))
    (setq loki-assistant-config--loading t)
    (loki-assistant-config--stop-poll)
    (loki-assistant-config--clear)
    (widget-insert (format "正在读取模块 %s 的配置…\n" id))
    (cl-labels ((load-module (metadata)
                  (unless (and (equal (alist-get 'id metadata) id)
                               (vectorp (alist-get 'items metadata))
                               (not (seq-empty-p (alist-get 'items metadata)))
                               (cl-every
                                (lambda (item)
                                  (and (stringp (alist-get 'key item))
                                       (stringp (alist-get 'name item))
                                       (member (loki-assistant-config--data-type item)
                                               '("string" "password" "integer" "number" "boolean"
                                                 "dictionary" "structure" "list" "password_reference"
                                                 "file_path" "executable"))))
                                (alist-get 'items metadata)))
                    (error "模块 %s 的配置元数据格式无效" id))
                  (loki-assistant-config--load-data metadata buffer generation)))
      (if module
          (condition-case err
              (load-module module)
            (error (loki-assistant-config--finish-load nil nil (error-message-string err))))
        (loki-assistant-request
         'get (concat "/meta/" (url-hexify-string id))
         :callback
         (lambda (response)
           (loki-assistant-config--with-current
            buffer generation
            (lambda ()
              (condition-case err
                  (progn
                    (unless (plist-get response :ok)
                      (error "%s" (loki-assistant-config--error response)))
                    (load-module (plist-get response :data)))
                (error
                 (loki-assistant-config--finish-load nil nil (error-message-string err))))))))))))

(defun loki-assistant-config-refresh ()
  "重新获取配置并保留未保存输入。"
  (interactive)
  (when (or loki-assistant-config--loading loki-assistant-config--saving-all
            (loki-assistant-config--busy-p)
            (cl-some #'loki-assistant-config--record-section-saving
                     loki-assistant-config--record-sections))
    (user-error "请等待当前请求完成"))
  (loki-assistant-config--load))

(defun loki-assistant-config--reload-model (reason)
  "保留当前控件，按 REASON 重新读取配置。"
  (setq loki-assistant-config--loading t)
  (loki-assistant-config--load-data loki-assistant-config--model
                                  (current-buffer) loki-assistant-config--generation reason))

(defun loki-assistant-config--load-after-save (response &optional automatic)
  "保留 RESPONSE 的提交结果，并读取配置与监控状态。"
  (when (plist-get response :ok)
    (setq loki-assistant-config--save-feedback
          (if (eq (plist-get response :status) 202) "修改已提交" "保存成功")))
  (if automatic
      (loki-assistant-config--reload-model 'autosave)
    (loki-assistant-config--load)))

(defun loki-assistant-config--submit (entry &optional callback)
  "保存 ENTRY，完成后 CALLBACK 接收成功标志。"
  (when (and loki-assistant-config--saving-all (not callback))
    (user-error "请等待批量保存完成"))
  (when (loki-assistant-config--entry-busy entry) (user-error "配置项正在处理"))
  (when (loki-assistant-config--entry-uncertain entry)
    (user-error "上次保存结果未知，请先等待处理完成并刷新核对"))
  (let ((buffer (current-buffer))
        (generation loki-assistant-config--generation)
        (module (loki-assistant-config--entry-module entry))
        (key (alist-get 'key (loki-assistant-config--entry-item entry)))
        (name (alist-get 'name (loki-assistant-config--entry-item entry)))
        (snapshot (widget-value (loki-assistant-config--entry-field entry)))
        (secret (equal (loki-assistant-config--data-type (loki-assistant-config--entry-item entry)) "password"))
        headers
        done)
    (cl-labels
        ((finish (success text &optional uncertain)
           (unless done
             (setq done t)
             (setf (loki-assistant-config--entry-busy entry) nil
                   (loki-assistant-config--entry-started-at entry) nil
                   (loki-assistant-config--entry-uncertain entry) uncertain
                   (loki-assistant-config--entry-error entry) (unless success text)
                   (loki-assistant-config--entry-result entry) (when success text))
             (loki-assistant-config--status entry)
             (unless (loki-assistant-config--busy-p)
               (loki-assistant-config--stop-wait-timer)
               (unless loki-assistant-config--saving-all
                 (loki-assistant-config--set-widget-text
                  loki-assistant-config--message (format "%s：%s" name text)
                  (if success 'success 'error))))
             (loki-assistant-config--sync-controls)
             (message "%s：%s" name text)
             (when callback (funcall callback success))))
         (in-buffer (action)
           (loki-assistant-config--with-current
            buffer generation
            (lambda ()
              (unless done
                (condition-case err (funcall action)
                  (error (finish nil (error-message-string err))))))))
         (save-failed (result &optional invalid-response)
           (let* ((unknown (or invalid-response
                               (member (plist-get result :error-code)
                                       '("timeout" "transport-error" "invalid-response"))))
                  (reason (loki-assistant-config--error result)))
             (finish nil
                     (if unknown
                         (concat "保存结果未知：" reason
                                 "；请等待处理完成后刷新核对，再决定是否重试。")
                       reason)
                     (not (null unknown)))))
         (store (value)
           (loki-assistant-config--begin entry 'saving)
           ;; 保存包含配置处理器的执行时间，独立于普通读取请求的超时。
           (loki-assistant-request
            'put (if secret
                     (loki-assistant-config--password-path module key)
                   (concat "/editing/" (url-hexify-string module) "/" (url-hexify-string key)))
            :body (loki-assistant-config--json (if secret `((value . ,value)) value))
            :headers headers
            :timeout loki-assistant-config-save-timeout
            :callback
            (lambda (response)
              (in-buffer
               (lambda ()
                 (let* ((data (plist-get response :data))
                        (status (and secret (listp data) (alist-get 'status data)))
                        (stored (if (and secret (member status '("confirmed" "pending")))
                                    `((module_id . ,module) (key . ,key) (source . "user")
                                      (value . t) (status . ,status))
                                  data)))
                   (cond
                    ((not (plist-get response :ok)) (save-failed response))
                    ((not (and (listp stored)
                               (equal (alist-get 'module_id stored) module)
                               (equal (alist-get 'key stored) key)
                               (loki-assistant-config--valid-value-p stored)))
                     (save-failed response t))
                    (t
                     (setf (loki-assistant-config--entry-value entry) (alist-get 'value stored)
                           (loki-assistant-config--entry-source entry) (alist-get 'source stored)
                           (loki-assistant-config--entry-pending entry)
                           (equal (alist-get 'status stored) "pending")
                           (loki-assistant-config--entry-baseline entry)
                           (loki-assistant-config--display-value
                            (loki-assistant-config--entry-item entry) (alist-get 'value stored)))
                     (unless (loki-assistant-config--entry-pending entry)
                       (setf (loki-assistant-config--entry-accepted entry) (alist-get 'value stored)
                             (loki-assistant-config--entry-monitor-error entry) nil))
                     ;; 按提交时的输入推进保存基线。
                     (when (equal snapshot (widget-value (loki-assistant-config--entry-field entry)))
                       (widget-value-set (loki-assistant-config--entry-field entry)
                                         (loki-assistant-config--entry-baseline entry)))
                     (loki-assistant-config--mark-field (loki-assistant-config--entry-field entry)
                                                         (loki-assistant-config--entry-item entry))
                     (loki-assistant-config--entry-sync-retry entry)
                     (finish t (cond ((loki-assistant-config--entry-pending entry) "提交已受理")
                                     ((loki-assistant-config--dirty-p entry)
                                      "提交值已保存；仍有新的编辑尚未保存。")
                                     (t "保存成功。"))))))))))))
      (condition-case err
          (let ((value (if secret snapshot (loki-assistant-config--value entry))))
            (when (eq (alist-get 'requires_local_auth
                                (loki-assistant-config--entry-item entry)) t)
              (setq headers (list (cons "Authorization"
                                        (concat "Bearer " (loki-assistant--module-api-token module))))))
            (store value))
        (error (finish nil (error-message-string err)))))))

(defun loki-assistant-config-save (&optional automatic)
  "把当前模块的原地编辑合在一个请求中保存。
AUTOMATIC 表示定时提交，连接中断后先读取快照再恢复。"
  (interactive)
  (when (or loki-assistant-config--loading loki-assistant-config--saving-all
            (loki-assistant-config--busy-p)
            (cl-some #'loki-assistant-config--record-section-saving
                     loki-assistant-config--record-sections))
    (user-error "请等待当前请求完成"))
  (when (cl-some #'loki-assistant-config--entry-uncertain loki-assistant-config--entries)
    (user-error "存在保存结果未知的配置项，请先刷新核对"))
  (let ((buffer (current-buffer))
        (generation loki-assistant-config--generation)
        (module loki-assistant-config--module-id)
        changes submitted rows requires-auth)
    (dolist (entry loki-assistant-config--entries)
      (when (loki-assistant-config--dirty-p entry)
        (let* ((item (loki-assistant-config--entry-item entry))
               (key (alist-get 'key item)))
          (when (equal (loki-assistant-config--data-type item) "password")
            (user-error "请用该密码字段旁的保存按钮提交"))
          (push `((path . [,key]) (operation . "set")
                  (value . ,(loki-assistant-config--value entry))) changes)
          (push (cons entry (widget-value (loki-assistant-config--entry-field entry))) submitted)
          (when (alist-get 'requires_local_auth item) (setq requires-auth t)))))
    (dolist (section loki-assistant-config--record-sections)
      (let* ((meta (loki-assistant-config--record-section-metadata section))
             (key (alist-get 'key (alist-get 'record meta)))
             (list-update (when (loki-assistant-config--unkeyed-list-p section)
                            (loki-assistant-config--list-update section))))
        (when (cdr list-update)
          (push `((path . [,key]) (operation . "set") (value . ,(car list-update))) changes))
        (maphash
         (lambda (id fields)
           (let ((patch (loki-assistant-config--row-patch section id)))
             (when (and (> (hash-table-count patch) 0) (alist-get 'requires_local_auth meta))
               (setq requires-auth t))
             (unless list-update
               (maphash (lambda (field value)
                          (push (append
                                 `((path . ,(if (string-empty-p id) (vector key field) (vector key id field)))
                                   (operation . ,(if (eq value :null) "remove" "set")))
                                 (unless (eq value :null) `((value . ,value))))
                                changes))
                        patch))
             (when (> (hash-table-count patch) 0)
               (push (list section id
                           (cl-loop for (field widget _) in fields
                                    when (gethash field patch) collect
                                    (cons field (loki-assistant-config--row-input-value widget))))
                     rows))))
         (loki-assistant-config--record-section-row-inputs section))))
    (unless (or changes automatic) (user-error "没有需要保存的修改"))
    (when changes
      (let ((headers (when requires-auth
                       (list (cons "Authorization" (concat "Bearer " (loki-assistant--module-api-token module)))))))
        (setq loki-assistant-config--saving-all t)
        (loki-assistant-config--set-widget-text loki-assistant-config--message "正在保存本模块修改…" 'warning)
        (loki-assistant-config--sync-controls)
        (loki-assistant-request
         'patch (concat "/editing/" (url-hexify-string module))
         :headers headers :body `((changes . ,(vconcat (nreverse changes))))
         :timeout loki-assistant-config-save-timeout
         :callback
         (lambda (response)
           (loki-assistant-config--with-current
            buffer generation
            (lambda ()
              (setq loki-assistant-config--saving-all nil)
              (loki-assistant-config--sync-controls)
              (let* ((saved (plist-get response :ok))
                     (recover (and automatic
                                   (member (plist-get response :error-code)
                                           '("service-discovery-failed" "transport-error" "timeout"
                                             "invalid-response" "config-retry-in-progress")))))
                (when (or saved recover)
                  (pcase-dolist (`(,section ,id ,fields) rows)
                    (loki-assistant-config--record-note-rename section id fields)
                    (when saved
                      (dolist (input (gethash id (loki-assistant-config--record-section-row-inputs section)))
                        (when-let* ((value (assoc (car input) fields)))
                          (setcar (cddr input) (cdr value)))))))
                (cond
                 (saved
                  (dolist (entry submitted)
                    (setf (loki-assistant-config--entry-baseline (car entry)) (cdr entry)))
                  (loki-assistant-config--load-after-save response automatic))
                 (recover
                  (setq loki-assistant-config--autosave-reconcile t)
                  (loki-assistant-config--set-widget-text
                   loki-assistant-config--message "等待服务恢复并核对配置…" 'warning)
                  (loki-assistant-config--queue-save 3))
                 (t
                  (loki-assistant-config--set-widget-text
                   loki-assistant-config--message (loki-assistant-config--error response) 'error))))))))))))

(defun loki-assistant-config--open-module (module)
  "打开 MODULE 的独立配置缓冲区，空闲时读取最新配置。"
  (let* ((id (alist-get 'id module))
         (buffer (get-buffer-create (format "*Loki 配置 · %s*" id))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'loki-assistant-config-mode)
        (loki-assistant-config-mode)
        (setq loki-assistant-config--module-id id))
      (unless (or loki-assistant-config--loading
                  loki-assistant-config--saving-all
                  (loki-assistant-config--busy-p)
                  (cl-some #'loki-assistant-config--dirty-p loki-assistant-config--entries)
                  (cl-some (lambda (section)
                             (or (loki-assistant-config--record-section-form section)
                                 (loki-assistant-config--record-section-saving section)))
                           loki-assistant-config--record-sections))
        (loki-assistant-config--load module)))
    (pop-to-buffer-same-window buffer)))

;;;###autoload
(defun loki-assistant-config ()
  "选择一个 services 模块并打开它的配置。"
  (interactive)
  (let ((window (selected-window))
        (generation (setq loki-assistant-config--selection-generation (list nil))))
    (loki-assistant-request
     'get "/meta"
     :callback
     (lambda (response)
       (when (and (eq generation loki-assistant-config--selection-generation)
                  (window-live-p window))
         (condition-case err
             (with-selected-window window
               (let ((choices
                      (mapcar (lambda (module)
                                (list (format "%s · %s" (alist-get 'name module)
                                                       (alist-get 'id module))
                                      module))
                              (loki-assistant-config--modules response))))
                 (unless choices (user-error "没有可配置的模块"))
                 (when-let* ((module (loki-assistant--read-menu "选择配置模块：" choices)))
                   (loki-assistant-config--open-module module))))
           (quit nil)
           (error (message "%s" (error-message-string err)))))))))

(defun loki-assistant-config--retry (path data-path headers timeout callback)
  "向 PATH 发送空 PUT，再读取 DATA-PATH 的最新配置。"
  (loki-assistant-request
   "PUT" path :headers headers :timeout timeout
   :callback
   (lambda (result)
     (loki-assistant-request "GET" data-path
                             :callback (lambda (data) (funcall callback result data))))))

(defun loki-assistant-config--retry-message (result)
  "从 RESULT 生成重试结果。"
  (cond ((not (plist-get result :ok)) (loki-assistant-config--error result))
        ((equal (alist-get 'status (plist-get result :data)) "pending") "仍待确认")
        (t "已确认")))

(defun loki-assistant-config--entry-sync-retry (entry)
  "按 ENTRY 的待确认状态更新重试按钮。"
  (let ((button (loki-assistant-config--entry-retry-button entry))
        (inhibit-read-only t))
    (cond
     ((and (loki-assistant-config--entry-pending entry)
           (not (loki-assistant-config--entry-monitor-error entry)) (not button))
      (save-excursion
        (goto-char (loki-assistant-config--entry-retry-point entry))
        (setq button (widget-create 'push-button :format " %[%v%]"
                                    :notify (lambda (&rest _) (loki-assistant-config--entry-retry entry))
                                    "重试"))
        (push button (loki-assistant-config--entry-buttons entry))
        (setf (loki-assistant-config--entry-retry-button entry) button)
        (widget-setup)))
     ((and button (or (not (loki-assistant-config--entry-pending entry))
                      (loki-assistant-config--entry-monitor-error entry)))
      (widget-delete button)
      (setf (loki-assistant-config--entry-buttons entry)
            (delq button (loki-assistant-config--entry-buttons entry))
            (loki-assistant-config--entry-retry-button entry) nil)))))

(defun loki-assistant-config--entry-retry (entry)
  "重新触发 ENTRY 的待确认变更。"
  (let* ((buffer (current-buffer))
         (generation loki-assistant-config--generation)
         (module (loki-assistant-config--entry-module entry))
         (item (loki-assistant-config--entry-item entry))
         (path (concat "/editing/" (url-hexify-string module) "/"
                       (url-hexify-string (alist-get 'key item))))
         (headers (when (eq (alist-get 'requires_local_auth item) t)
                    (list (cons "Authorization" (concat "Bearer " (loki-assistant--module-api-token module))))))
         (snapshot (widget-value (loki-assistant-config--entry-field entry)))
         (dirty (loki-assistant-config--dirty-p entry)))
    (when (or (loki-assistant-config--entry-busy entry) (not (loki-assistant-config--entry-pending entry)))
      (user-error "此配置项当前无法重试"))
    (loki-assistant-config--begin entry 'saving)
    (loki-assistant-config--retry
     path path headers loki-assistant-config-save-timeout
     (lambda (result data)
       (loki-assistant-config--with-current
        buffer generation
        (lambda ()
          (setf (loki-assistant-config--entry-busy entry) nil
                (loki-assistant-config--entry-started-at entry) nil
                (loki-assistant-config--entry-error entry)
                (unless (plist-get result :ok) (loki-assistant-config--retry-message result))
                (loki-assistant-config--entry-result entry)
                (when (plist-get result :ok) (loki-assistant-config--retry-message result)))
          (when (or (plist-get data :ok) (equal (plist-get data :error-code) "config-not-set"))
            (let* ((stored (plist-get data :data))
                   (value (if (assq 'value stored) (alist-get 'value stored) :null))
                   (baseline (loki-assistant-config--display-value item value)))
              (setf (loki-assistant-config--entry-value entry) value
                    (loki-assistant-config--entry-source entry) (alist-get 'source stored)
                    (loki-assistant-config--entry-baseline entry) baseline
                    (loki-assistant-config--entry-pending entry) (not (seq-empty-p (alist-get 'pending stored))))
              (when (and (not dirty)
                         (equal snapshot (widget-value (loki-assistant-config--entry-field entry))))
                (widget-value-set (loki-assistant-config--entry-field entry) baseline)
                (loki-assistant-config--mark-field (loki-assistant-config--entry-field entry) item))))
          (loki-assistant-config--entry-sync-retry entry)
          (loki-assistant-config--status entry)
          (unless (loki-assistant-config--busy-p) (loki-assistant-config--stop-wait-timer))
          (loki-assistant-config--sync-controls)))))))

;;; 结构化配置项

(cl-defstruct (loki-assistant-config--record-section
               (:constructor loki-assistant-config--record-create))
  buffer module model metadata start end widgets records
  (row-inputs (make-hash-table :test #'equal))
  (drafts (make-hash-table :test #'equal))
  form form-baseline form-id form-generation inputs saving notice)

(defvar-local loki-assistant-config--record-sections nil)
(defvar-local loki-assistant-config--record-renames nil)

(defun loki-assistant-config--record-field (key object)
  "读取 OBJECT 中 Metadata 指定的 KEY。"
  (when (stringp key)
    (let ((value (alist-get (intern key) object)))
      (unless (eq value :null) value))))

(defun loki-assistant-config--record-data-path (section key &optional id)
  "返回 SECTION 的配置项 KEY 或记录 ID 的本机路径。"
  (mapconcat #'url-hexify-string
             (delq nil (list "" "editing" (loki-assistant-config--record-section-module section)
                             key id))
             "/"))

(defun loki-assistant-config--record-header (section)
  "构造 SECTION 的本机鉴权请求头。"
  (let ((module (loki-assistant-config--record-section-module section)))
    (list (cons "Authorization" (concat "Bearer " (loki-assistant--module-api-token module))))))

(defun loki-assistant-config--record-alive-p (section)
  "判断 SECTION 所在的配置页是否仍然有效。"
  (buffer-live-p (loki-assistant-config--record-section-buffer section)))

(defun loki-assistant-config--record-button (section label function &optional disabled)
  "在 SECTION 中加入调用 FUNCTION 的 LABEL 按钮。"
  (let ((widget (widget-create 'push-button
                               :notify (lambda (&rest _) (funcall function)) label)))
    (when disabled (widget-apply widget :deactivate))
    (push widget (loki-assistant-config--record-section-widgets section))))

(defun loki-assistant-config--record-record-meta (section)
  "获取 SECTION 的记录声明。"
  (alist-get 'record (loki-assistant-config--record-section-metadata section)))

(defun loki-assistant-config--record-note-rename (section id submitted)
  "记录 SECTION 中 ID 已提交的新主键，以便确认后迁移草稿。"
  (when (alist-get 'mutable_key (loki-assistant-config--record-section-metadata section))
    (let* ((key (alist-get 'id_field (loki-assistant-config--record-record-meta section)))
           (candidate (cdr (assoc key submitted))))
      (when (and candidate (not (equal id candidate)))
        (setf (alist-get id (alist-get section loki-assistant-config--record-renames) nil nil #'equal)
              candidate)))))

(defun loki-assistant-config--record-default (template values)
  "用已录入的 VALUES 展开默认值 TEMPLATE。"
  (when (stringp template)
    (replace-regexp-in-string
     "{\\([a-z_]+\\)\\(:lowercase\\)?}"
     (lambda (match)
       (let ((value (cdr (assoc (match-string 1 match) values))))
         (if (match-string 2 match) (downcase (or value "")) (or value ""))))
     template t t)))

(defun loki-assistant-config--record-remember-form (section)
  "保存 SECTION 上的输入，供重绘时恢复。"
  (when-let* ((inputs (loki-assistant-config--record-section-inputs section)))
    (setf (loki-assistant-config--record-section-form section)
          (mapcar (lambda (entry) (cons (car entry) (widget-value (cdr entry)))) inputs))))

(defun loki-assistant-config--record-detach ()
  "刷新配置页时暂存记录表单。"
  (dolist (section loki-assistant-config--record-sections)
    (loki-assistant-config--record-remember-form section)
    (loki-assistant-config--record-remember-rows section)
    (clrhash (loki-assistant-config--record-section-row-inputs section))
    (when-let* ((start (loki-assistant-config--record-section-start section)))
      (set-marker start nil)
      (set-marker (loki-assistant-config--record-section-end section) nil))
    (setf (loki-assistant-config--record-section-start section) nil
          (loki-assistant-config--record-section-end section) nil
          (loki-assistant-config--record-section-widgets section) nil
          (loki-assistant-config--record-section-inputs section) nil)))

(defun loki-assistant-config--record-stop ()
  "关闭配置页时注销各记录区块。"
  (dolist (section loki-assistant-config--record-sections)
    (setf (loki-assistant-config--record-section-buffer section) nil)))

(defun loki-assistant-config--record-display-value (field value show-all)
  "返回 FIELD 的可显示文本，密码字段只显示保存状态。"
  (cond ((and show-all (or (null value) (equal value ""))) "未设置")
        ((loki-assistant-config--field-reference field)
         (loki-assistant-config--type-display field value))
        ((equal (loki-assistant-config--data-type field) "password") "已保存")
        (t (format "%s" value))))

(defun loki-assistant-config--type-display (field value)
  "将 FIELD 中的引用 VALUE 显示成候选名称。"
  (let* ((reference (loki-assistant-config--field-reference field))
         (choices (and loki-assistant-config--type-labels
                       (gethash reference loki-assistant-config--type-labels)))
         (multi (equal (loki-assistant-config--data-type field) "list"))
         (keys (cond ((and multi (vectorp value)) (append value nil))
                     ((and (stringp value) (not (string-empty-p value))) (list value)))))
    (if keys
        (mapconcat (lambda (key) (or (car (and (listp choices) (rassoc key choices))) key))
                   keys "、")
      "未设置")))

(defun loki-assistant-config--update-type-widget (widget field input)
  "更新 WIDGET 中 FIELD 的 INPUT 和显示名称。"
  (let* ((value (loki-assistant-config--parse-input field input))
         (label (loki-assistant-config--type-display field value)))
    (unless (and (equal label (widget-get widget :tag)) (equal input (widget-value widget)))
      (let ((inactive (widget-get widget :inactive))
            (inhibit-read-only t))
        (widget-put widget :tag label)
        (widget-value-set widget input)
        (when inactive (widget-apply widget :deactivate))))))

(defun loki-assistant-config--request-type-labels (section reference)
  "加载 SECTION 中 REFERENCE 的候选名称，并刷新相关控件。"
  (unless loki-assistant-config--type-labels
    (setq loki-assistant-config--type-labels (make-hash-table :test #'equal)))
  (let ((buffer (current-buffer))
        (cache loki-assistant-config--type-labels))
    (when (eq (gethash reference cache :missing) :missing)
      (puthash reference :loading cache)
      (loki-assistant-config--type-choices
       (loki-assistant-config--record-section-model section) reference nil
       (lambda (choices)
         (when (buffer-live-p buffer)
           (with-current-buffer buffer
             (when (eq cache loki-assistant-config--type-labels)
               (puthash reference choices cache)
               (with-silent-modifications
                 (dolist (current loki-assistant-config--record-sections)
                   (dolist (widget (loki-assistant-config--record-section-widgets current))
                     (when-let* ((field (widget-get widget :loki-reference-field))
                                 ((equal reference (loki-assistant-config--field-reference field))))
                       (loki-assistant-config--update-type-widget widget field (widget-value widget))
                       (when-let* ((update (widget-get widget :loki-edited)))
                         (funcall update))))))))))))))

(defun loki-assistant-config--reference-widget (section field input &optional read-only)
  "显示 SECTION 中 FIELD 的引用 INPUT，支持按名称编辑。"
  (let* ((value (loki-assistant-config--parse-input field input))
         (widget (widget-create
                  (if read-only 'item 'push-button)
                  :format (if read-only "%t" "%[%v%]")
                  :tag (loki-assistant-config--type-display field value)
                  :loki-reference-field field
                  :notify (lambda (widget &rest _)
                            (loki-assistant-config--choose-typed-field section field widget))
                  input)))
    (push widget (loki-assistant-config--record-section-widgets section))
    (loki-assistant-config--request-type-labels section (loki-assistant-config--field-reference field))
    widget))

(defun loki-assistant-config--row-input-value (widget)
  "读取 WIDGET 的输入，并保留用户输入的掩码字符。"
  (if (widget-get widget :secret)
      (let ((start (widget-field-start widget))
            (end (widget-field-text-end widget)))
        (with-current-buffer (widget-field-buffer widget)
          (apply #'string
                 (cl-loop for position from start below end
                          collect (or (get-char-property position 'secret)
                                      (char-after position))))))
    (widget-value widget)))

(defun loki-assistant-config--row-input (section id field value before changed)
  "显示 SECTION 中 ID 的 FIELD 控件及其生效值 BEFORE。"
  (let* ((key (alist-get 'key field))
         (password (equal (loki-assistant-config--data-type field) "password"))
         (baseline (if (or password (null value) (eq value :null)) ""
                     (if (stringp value) value (loki-assistant-config--json value))))
         (draft (assoc key (gethash id (loki-assistant-config--record-section-drafts section))))
         (input (if draft (cdr draft) baseline))
         (reference (loki-assistant-config--field-reference field))
         (previous (if (or (null before) (eq before :null)) "未设置"
                     (loki-assistant-config--record-display-value field before t)))
         (prefix (propertize (format "%s → " previous) 'face 'shadow))
         (anchor (copy-marker (point)))
         (widget (progn
                   (when (and changed (not reference)) (widget-insert prefix))
                   (if reference
                       (loki-assistant-config--reference-widget section field input)
                     (widget-create 'editable-field :format "%v"
                                  :keymap loki-assistant-config--field-keymap
                                  :size 40 :value input :secret (and password ?*)
                                  :value-face (loki-assistant-config--input-face field input)))))
         (difference (make-overlay anchor anchor)))
    (set-marker anchor nil)
    (overlay-put difference 'loki-config-difference t)
    (if reference
        (let ((update
               (lambda ()
                 (let ((draft (not (equal baseline (widget-value widget)))))
                   (overlay-put difference 'before-string
                                (when (or changed draft)
                                  (propertize
                                   (format "%s%s → " (if draft "未保存 · " "")
                                           (loki-assistant-config--type-display field before))
                                   'face 'shadow)))))))
          (widget-put widget :loki-edited update)
          (funcall update))
      (unless (or changed (equal baseline input))
        (overlay-put difference 'before-string prefix))
      (widget-put widget :notify
                  (lambda (&rest _)
                    (loki-assistant-config--mark-field widget field)
                    (overlay-put difference 'before-string
                                 (unless (or changed
                                             (equal baseline (loki-assistant-config--row-input-value widget)))
                                   prefix))))
      (push widget (loki-assistant-config--record-section-widgets section))
      (loki-assistant-config--record-candidate-button section field widget))
    (push (list key widget baseline)
          (gethash id (loki-assistant-config--record-section-row-inputs section)))))

(defun loki-assistant-config--record-remember-rows (section)
  "按记录主键保存 SECTION 中未提交的控件输入。"
  (maphash
   (lambda (id fields)
     (puthash id
              (cl-loop for (key widget baseline) in fields
                       for value = (loki-assistant-config--row-input-value widget)
                       unless (equal value baseline) collect (cons key value))
              (loki-assistant-config--record-section-drafts section)))
   (loki-assistant-config--record-section-row-inputs section)))

(defun loki-assistant-config--row-patch (section id)
  "按控件和元数据生成 SECTION 中 ID 的字段修改。"
  (let ((fields (alist-get 'fields (loki-assistant-config--record-record-meta section)))
        (body (make-hash-table :test #'equal)))
    (dolist (entry (gethash id (loki-assistant-config--record-section-row-inputs section)))
      (pcase-let ((`(,key ,widget ,baseline) entry))
        (let ((input (loki-assistant-config--row-input-value widget)))
          (unless (equal input baseline)
            (let ((field (seq-find (lambda (field) (equal key (alist-get 'key field))) fields)))
              (puthash key (if (string-empty-p input) :null
                             (loki-assistant-config--parse-input field input)) body))))))
    body))

(defun loki-assistant-config--unkeyed-list-p (section)
  "判断 SECTION 是否编辑无主键结构列表。"
  (let ((metadata (loki-assistant-config--record-section-metadata section)))
    (and (not (alist-get 'single metadata))
         (not (alist-get 'id_field (alist-get 'record metadata))))))

(defun loki-assistant-config--list-update (section &optional omit)
  "返回 SECTION 的修改后列表及修改条目。OMIT 是要删除的条目。"
  (let (records changed)
    (dolist (entry (loki-assistant-config--record-section-records section))
      (unless (equal omit (car entry))
        (let* ((record (copy-tree (cdr entry)))
               (patch (loki-assistant-config--row-patch section (car entry))))
          (when (> (hash-table-count patch) 0) (push (car entry) changed))
          (maphash (lambda (field value)
                     (let ((key (intern field)))
                       (if (eq value :null)
                           (setq record (assq-delete-all key record))
                         (setf (alist-get key record) value))))
                   patch)
          (push (or record (make-hash-table :test #'equal)) records))))
    (cons (vconcat (nreverse records)) changed)))

(defun loki-assistant-config--save-unkeyed-list (section &optional omit)
  "保存 SECTION 的列表修改，或删除其中的 OMIT。"
  (when (loki-assistant-config--record-section-saving section)
    (user-error "请等待当前请求完成"))
  (pcase-let* ((`(,value . ,changed) (loki-assistant-config--list-update section omit))
               (buffer (loki-assistant-config--record-section-buffer section))
               (key (alist-get 'key (loki-assistant-config--record-record-meta section))))
    (unless (or omit changed) (user-error "没有修改的字段"))
    (when (or (null omit) (yes-or-no-p "删除这条记录？"))
      (setf (loki-assistant-config--record-section-saving section) t)
      (loki-assistant-config--record-render section)
      (loki-assistant-request
       "PUT" (loki-assistant-config--record-data-path section key) :body value
       :timeout (loki-assistant-config--record-timeout section)
       :headers (when (alist-get 'requires_local_auth (loki-assistant-config--record-section-metadata section))
                  (loki-assistant-config--record-header section))
       :callback
       (lambda (response)
         (when (loki-assistant-config--record-alive-p section)
           (with-current-buffer buffer
             (setf (loki-assistant-config--record-section-saving section) nil)
             (if (plist-get response :ok)
                 (progn
                   (clrhash (loki-assistant-config--record-section-row-inputs section))
                   (clrhash (loki-assistant-config--record-section-drafts section))
                   (loki-assistant-config--load))
               (setf (loki-assistant-config--record-section-notice section)
                     (loki-assistant-config--error response))
               (loki-assistant-config--record-render section)))))))))

(defun loki-assistant-config--row-save (section id)
  "提交 SECTION 中 ID 的原地编辑。"
  (when (loki-assistant-config--record-section-saving section)
    (user-error "请等待当前请求完成"))
  (let* ((metadata (loki-assistant-config--record-section-metadata section))
         (key (alist-get 'key (loki-assistant-config--record-record-meta section)))
         (path (loki-assistant-config--record-data-path section key (unless (string-empty-p id) id)))
         (headers (cons '("Content-Type" . "application/merge-patch+json")
                        (when (eq (alist-get 'requires_local_auth metadata) t)
                          (loki-assistant-config--record-header section))))
         (body (loki-assistant-config--row-patch section id))
         (buffer (loki-assistant-config--record-section-buffer section)))
    (when (zerop (hash-table-count body)) (user-error "没有修改的字段"))
    (loki-assistant-config--record-remember-rows section)
    (let ((submitted (copy-tree (gethash id (loki-assistant-config--record-section-drafts section)))))
      (setf (loki-assistant-config--record-section-saving section) t)
      (loki-assistant-config--set-widget-text loki-assistant-config--message "正在保存记录修改…" 'warning)
      (loki-assistant-request
       "PATCH" path :body body :headers headers
       :timeout (loki-assistant-config--record-timeout section)
       :callback
       (lambda (response)
         (when (loki-assistant-config--record-alive-p section)
           (with-current-buffer buffer
             (setf (loki-assistant-config--record-section-saving section) nil)
             (if (or (plist-get response :ok) (eq (plist-get response :status) 422))
                 (progn
                   (when (plist-get response :ok)
                     (loki-assistant-config--record-note-rename section id submitted))
                   (loki-assistant-config--record-remember-rows section)
                   (puthash id
                            (cl-remove-if (lambda (field) (member field submitted))
                                          (gethash id (loki-assistant-config--record-section-drafts section)))
                            (loki-assistant-config--record-section-drafts section))
                   (clrhash (loki-assistant-config--record-section-row-inputs section))
                   (loki-assistant-config--load-after-save response))
               (setf (loki-assistant-config--record-section-notice section)
                     (loki-assistant-config--error response))
               (loki-assistant-config--set-widget-text
                loki-assistant-config--message (loki-assistant-config--error response) 'error)
               (loki-assistant-config--record-render section)))))))))

(defun loki-assistant-config--record-rows (section)
  "在 SECTION 中原地显示记录字段、改动和监控结果。"
  (let* ((metadata (loki-assistant-config--record-section-metadata section))
         (record-meta (alist-get 'record metadata))
         (id-field (alist-get 'id_field record-meta))
         (single (alist-get 'single metadata))
         (saving (loki-assistant-config--record-section-saving section))
         (unkeyed (loki-assistant-config--unkeyed-list-p section))
         (read-only (eq (alist-get 'read_only metadata) t)))
    (dolist (entry (loki-assistant-config--record-section-records section))
      (let* ((id (car entry))
             (record (cdr entry))
             (accepted (or (alist-get 'accepted record) record))
             (editable (and (not read-only) (not (alist-get 'delete_pending record))))
             (key (loki-assistant-config--record-field id-field accepted))
             (title (or (loki-assistant-config--record-field
                         (alist-get 'label_field record-meta) accepted)
                        key))
             (status (cond ((alist-get 'delete_pending record) "待删除")
                           ((alist-get 'validation_error record) "处理失败")
                           ((alist-get 'pending record) "待确认"))))
        (when (or title status)
          (when title
            (insert (propertize title 'face 'bold))
            (when (and key (not (equal title key))) (insert " [" key "]")))
          (when status
            (when title (insert "  "))
            (insert status))
          (insert "\n"))
        (dolist (field (append (alist-get 'fields record-meta) nil))
          (let* ((key (alist-get 'key field))
                 (value (loki-assistant-config--record-field key record))
                 (changed (memq (intern key) (alist-get 'changed record)))
                 (password (equal (loki-assistant-config--data-type field) "password")))
            (insert "  " (alist-get 'label field) "  ")
            (if (and editable
                     (or (alist-get 'mutable_key metadata) (not (equal key id-field)))
                     (not (alist-get 'read_only field)))
                (progn
                  (when (and password value)
                    (insert (if changed "已更换  " "已设置  ")))
                  (loki-assistant-config--row-input
                   section id field value
                   (loki-assistant-config--record-field key accepted) changed)
                  (when (and unkeyed saving)
                    (widget-apply (cadar (gethash id (loki-assistant-config--record-section-row-inputs section)))
                                  :deactivate)))
              (if (loki-assistant-config--field-reference field)
                  (loki-assistant-config--reference-widget
                   section field (if (vectorp value) (loki-assistant-config--json value) (or value "")) t)
                (insert (loki-assistant-config--record-display-value field value t))))
            (when (and password (not unkeyed))
              (widget-insert " ")
              (push (loki-assistant-config--password-button
                     (loki-assistant-config--record-section-module section)
                     (alist-get 'key record-meta) (unless single id) key)
                    (loki-assistant-config--record-section-widgets section)))
            (insert "\n")))
        (when-let* ((reason (alist-get 'validation_error record)))
          (insert "  " (propertize reason 'face 'error) "\n"))
        (when (and editable (not unkeyed))
          (insert "  ")
          (loki-assistant-config--record-button
           section "保存修改" (lambda () (loki-assistant-config--row-save section id)) saving)
          (when (and id-field (not single))
            (insert "  ")
            (loki-assistant-config--record-button
             section "删除" (lambda () (loki-assistant-config--record-delete section id)) saving)))
        (when (and editable unkeyed)
          (insert "  ")
          (loki-assistant-config--record-button
           section "删除" (lambda () (loki-assistant-config--save-unkeyed-list section id)) saving))
        (insert "\n\n")))))

(defun loki-assistant-config--record-allowed-field-p (section field existing)
  "判断 FIELD 是否用于 SECTION 当前的新增或 EXISTING 记录。"
  (let ((create-fields (alist-get 'create_fields
                                  (loki-assistant-config--record-section-metadata section))))
    (and (not (eq (alist-get 'read_only field) t))
         (or existing (seq-empty-p create-fields)
             (seq-contains-p create-fields (alist-get 'key field) #'equal)))))

(defun loki-assistant-config--record-form (section)
  "在 SECTION 中显示当前记录的内嵌表单。"
  (when-let* ((form (loki-assistant-config--record-section-form section)))
    (let* ((record (loki-assistant-config--record-record-meta section))
           (id (loki-assistant-config--record-section-form-id section))
           (row (and id (cdr (assoc id (loki-assistant-config--record-section-records section)))))
           (saving (loki-assistant-config--record-section-saving section)))
      (insert (if id (concat "编辑" (unless (string-empty-p id) (concat "  " id)))
                (or (alist-get 'add_label record) "新增")) "\n")
      (dolist (field (append (alist-get 'fields record) nil))
        (let ((key (alist-get 'key field)))
          (cond
           ((and row (eq (alist-get 'show_all_fields record) t)
                 (eq (alist-get 'read_only field) t)
                 (not (equal key (alist-get 'id_field record))))
            (insert "  " (alist-get 'label field) "  "
                    (loki-assistant-config--record-display-value
                     field (loki-assistant-config--record-field key row) t)
                    "\n"))
           ((and (loki-assistant-config--record-allowed-field-p section field id)
                 (not (and id (equal key (alist-get 'id_field record)))))
            (insert "  " (alist-get 'label field) "  ")
            (let* ((value (or (cdr (assoc key form)) ""))
                   (reference (loki-assistant-config--field-reference field))
                   (widget (if reference
                               (loki-assistant-config--reference-widget section field value)
                             (widget-create 'editable-field :format "%v"
                                            :keymap loki-assistant-config--field-keymap
                                            :loki-submit (lambda () (loki-assistant-config--record-save section))
                                            :size 45 :value value
                                            :value-face (loki-assistant-config--input-face field value)
                                            :notify (lambda (input &rest _)
                                                      (loki-assistant-config--mark-field input field))
                                            :secret (when (equal (loki-assistant-config--data-type field) "password") ?*)))))
              (push (cons key widget) (loki-assistant-config--record-section-inputs section))
              (when saving (widget-apply widget :deactivate))
              (unless reference
                (push widget (loki-assistant-config--record-section-widgets section))
                (loki-assistant-config--record-candidate-button section field widget saving)))
            (when-let* ((help (alist-get 'description (loki-assistant-config--record-field "checker" field))))
              (when (stringp help) (insert "  " help)))
            (when (stringp (alist-get 'default_template field))
              (insert "  留空使用默认值"))
            (insert "\n")))))
      (insert "  ")
      (loki-assistant-config--record-button
       section (if saving "正在保存…" "保存记录")
       (lambda () (loki-assistant-config--record-save section)) saving)
      (insert "  ")
      (loki-assistant-config--record-button
       section "取消编辑" (lambda () (loki-assistant-config--record-edit section nil t)) saving)
      (insert "\n\n"))))

(defun loki-assistant-config--record-render (section)
  "仅重绘 SECTION，保留配置页其他控件。"
  (when (and (loki-assistant-config--record-alive-p section)
             (loki-assistant-config--record-section-start section))
    (with-current-buffer (loki-assistant-config--record-section-buffer section)
      (let* ((inhibit-read-only t)
             (inhibit-modification-hooks t)
             (modified (buffer-modified-p))
             (start (loki-assistant-config--record-section-start section))
             (end (loki-assistant-config--record-section-end section))
             (offset (and (<= start (point)) (< (point) end) (- (point) start))))
        (loki-assistant-config--record-remember-form section)
        (loki-assistant-config--record-remember-rows section)
        (clrhash (loki-assistant-config--record-section-row-inputs section))
        (save-excursion
          (remove-overlays start end 'loki-config-difference t)
          (mapc #'widget-delete (loki-assistant-config--record-section-widgets section))
          (setf (loki-assistant-config--record-section-widgets section) nil
                (loki-assistant-config--record-section-inputs section) nil)
          (delete-region start end)
          (goto-char start)
          (let* ((metadata (loki-assistant-config--record-section-metadata section))
                 (record (alist-get 'record metadata))
                 (read-only (eq (alist-get 'read_only metadata) t)))
            (insert (propertize (alist-get 'title metadata) 'face 'bold) "\n")
            (unless (or read-only
                        (and (alist-get 'single metadata)
                             (loki-assistant-config--record-section-records section)))
              (loki-assistant-config--record-button
               section (or (alist-get 'add_label record) (if (alist-get 'single metadata) "设置" "新增"))
               (lambda () (loki-assistant-config--record-edit section nil))
               (loki-assistant-config--record-section-saving section)))
            (when (and (not read-only)
                       (loki-assistant-config--unkeyed-list-p section)
                       (loki-assistant-config--record-section-records section))
              (widget-insert " ")
              (loki-assistant-config--record-button
               section "保存列表修改" (lambda () (loki-assistant-config--save-unkeyed-list section))
               (loki-assistant-config--record-section-saving section)))
            (insert "\n\n"))
          (when-let* ((notice (loki-assistant-config--record-section-notice section)))
            (insert notice "\n\n"))
          (loki-assistant-config--record-form section)
          (loki-assistant-config--record-rows section)
          (set-marker end (point))
          (widget-setup))
        (when offset (goto-char (min (+ start offset) end)))
        (restore-buffer-modified-p modified)))))

(defun loki-assistant-config--record-edit (section id &optional cancel)
  "为 SECTION 打开记录 ID 的表单。CANCEL 关闭表单。"
  (setf (loki-assistant-config--record-section-inputs section) nil
        (loki-assistant-config--record-section-form-id section) id
        (loki-assistant-config--record-section-form-generation section) (list nil)
        (loki-assistant-config--record-section-notice section) nil
        (loki-assistant-config--record-section-form section)
        (unless cancel
          (let* ((record (and id (cdr (assoc id (loki-assistant-config--record-section-records section)))))
                 (fields (alist-get 'fields (loki-assistant-config--record-record-meta section))))
            (mapcar (lambda (field)
                      (let ((key (alist-get 'key field)))
                        (let ((value (loki-assistant-config--record-field key record)))
                          (cons key (cond ((or (null value) (equal (loki-assistant-config--data-type field) "password")) "")
                                          ((stringp value) value)
                                          (t (loki-assistant-config--json value)))))))
                    (append fields nil)))))
  (setf (loki-assistant-config--record-section-form-baseline section)
        (copy-tree (loki-assistant-config--record-section-form section)))
  (loki-assistant-config--record-render section))

(defun loki-assistant-config--record-candidate-button (section field widget &optional disabled)
  "为 SECTION 中的 FIELD 提供已有条目选择按钮。"
  (when-let* ((options (alist-get 'options field)))
    (widget-insert " ")
    (loki-assistant-config--record-button
     section "选择已有条目"
     (lambda () (loki-assistant-config--record-choose
                 section (alist-get 'key field) options widget))
     disabled)))

(defun loki-assistant-config--choose-typed-field (section field widget)
  "编辑 SECTION 中 FIELD 对应的 WIDGET，写入候选的键。"
  (let* ((buffer (current-buffer))
         (marker (widget-get widget :from))
         (input (widget-value widget))
         (multi (equal (loki-assistant-config--data-type field) "list"))
         (value (loki-assistant-config--parse-input field input))
         (selected (cond ((and multi (vectorp value)) value)
                         ((and (not multi) (not (string-empty-p input))) (list input)))))
    (loki-assistant-config--type-choices
     (loki-assistant-config--record-section-model section)
     (loki-assistant-config--field-reference field)
     selected
     (lambda (choices)
       (when (and (buffer-live-p buffer) (eq (marker-buffer marker) buffer))
         (with-current-buffer buffer
           (when (equal (widget-value widget) input)
             (let* ((label (alist-get 'label field))
                    (result (if multi
                                (loki-assistant-config--json
                                 (loki-assistant-config--read-candidates label choices selected))
                              (let ((choice (completing-read
                                             (concat label "：") choices nil t nil nil
                                             (car (rassoc (car selected) choices)))))
                                (or (cdr (assoc choice choices)) "")))))
               (when (and (eq (marker-buffer marker) buffer) (not (equal result input)))
                 (loki-assistant-config--update-type-widget widget field result)
                 (widget-setup)
                 (when-let* ((update (widget-get widget :loki-edited)))
                   (funcall update)
                   (loki-assistant-config--queue-save 0)))))))))))


(defun loki-assistant-config--record-choose (section key options &optional inline)
  "读取 OPTIONS 中的已有条目，设置 SECTION 的字段 KEY。"
  (let* ((generation (loki-assistant-config--record-section-form-generation section))
         (buffer (loki-assistant-config--record-section-buffer section)))
    (loki-assistant-request
     "GET" (alist-get 'path options)
     :callback
     (lambda (response)
       (when (and (loki-assistant-config--record-alive-p section)
                  (eq generation (loki-assistant-config--record-section-form-generation section)))
         (with-current-buffer buffer
           (let ((items (loki-assistant-config--record-field
                         (alist-get 'items_field options) (plist-get response :data))))
             (if (and (plist-get response :ok) (vectorp items))
                 (when-let* ((widget (or inline (cdr (assoc key (loki-assistant-config--record-section-inputs section)))))
                            (marker (widget-get widget :from))
                            ((marker-buffer marker))
                            ((> (length items) 0)))
                   (let ((selected (completing-read "选择已有条目：" (append items nil) nil t)))
                     (when (and (not (string-empty-p selected))
                                (marker-buffer marker))
                       (widget-value-set widget selected)
                       (when inline (loki-assistant-config--queue-save 0)))))
               (message "%s" (loki-assistant-config--error response))))))))))

(defun loki-assistant-config--record-records (value record single)
  "将配置 VALUE 转为 RECORD 的界面行。"
  (if single
      (when (listp value) (list (cons "" value)))
    (when (vectorp value)
      (cl-loop for item across value for index from 1
               collect (cons (or (loki-assistant-config--record-field
                                  (alist-get 'id_field record) item)
                                 (number-to-string index))
                             item)))))

(defun loki-assistant-config--record-retry (section id)
  "重新触发 SECTION 中 ID 对应的待确认变更。"
  (let* ((key (alist-get 'key (loki-assistant-config--record-record-meta section)))
         (path (loki-assistant-config--record-data-path section key (unless (string-empty-p id) id)))
         (data-path (loki-assistant-config--record-data-path section key))
         (headers (when (eq (alist-get 'requires_local_auth
                                      (loki-assistant-config--record-section-metadata section)) t)
                    (loki-assistant-config--record-header section))))
    (when (loki-assistant-config--record-section-saving section)
      (user-error "请等待当前请求完成"))
    (setf (loki-assistant-config--record-section-saving section) t
          (loki-assistant-config--record-section-notice section) "正在重试…")
    (loki-assistant-config--record-render section)
    (loki-assistant-config--retry
     path data-path headers (loki-assistant-config--record-timeout section)
     (lambda (result data)
       (when (loki-assistant-config--record-alive-p section)
         (setf (loki-assistant-config--record-section-saving section) nil
               (loki-assistant-config--record-section-notice section)
               (loki-assistant-config--retry-message result))
         (loki-assistant-config--record-clear-rejected-fields section id result)
         (when (or (plist-get data :ok) (equal (plist-get data :error-code) "config-not-set"))
           (loki-assistant-config--record-set-data section (plist-get data :data)))
         (loki-assistant-config--record-render section))))))

(defun loki-assistant-config--record-clear-rejected-fields (section id response)
  "按 RESPONSE 清除 SECTION 中 ID 的已拒绝密码字段。"
  (let ((headers (plist-get response :headers))
        (case-fold-search t))
    (when (and (stringp headers)
               (string-match "^x-loki-config-cleared-fields:[ \t]*\\([^\r\n]+\\)" headers))
      (let ((keys (split-string (match-string 1 headers) "[ ,\t]+" t))
            (row (assoc id (loki-assistant-config--record-section-records section))))
        (when row
          (setcdr row
                  (seq-remove (lambda (field) (member (symbol-name (car field)) keys))
                              (cdr row)))
          (setf (alist-get 'pending (cdr row)) t
                (alist-get 'validation_error (cdr row)) (loki-assistant-config--error response)))
        (when (equal id (loki-assistant-config--record-section-form-id section))
          (dolist (key keys)
            (when-let* ((input (cdr (assoc key (loki-assistant-config--record-section-inputs section)))))
              (widget-apply input :activate)
              (widget-value-set input ""))))))))

(defun loki-assistant-config--record-delete (section id)
  "确认后删除 SECTION 中主键为 ID 的记录。"
  (when (loki-assistant-config--record-section-saving section)
    (user-error "请等待当前请求完成"))
  (when (yes-or-no-p (format "删除配置记录 %s？" id))
    (let* ((metadata (loki-assistant-config--record-section-metadata section))
           (key (alist-get 'key (loki-assistant-config--record-record-meta section)))
           (headers (when (eq (alist-get 'requires_local_auth metadata) t)
                      (loki-assistant-config--record-header section))))
      (setf (loki-assistant-config--record-section-saving section) t
            (loki-assistant-config--record-section-notice section) "正在删除…")
      (loki-assistant-config--record-render section)
      (loki-assistant-request
       "DELETE" (loki-assistant-config--record-data-path section key id)
       :headers headers :timeout (loki-assistant-config--record-timeout section)
       :callback
       (lambda (response)
         (when (loki-assistant-config--record-alive-p section)
           (setf (loki-assistant-config--record-section-saving section) nil)
           (let ((records (loki-assistant-config--record-section-records section)))
             (setf
              (loki-assistant-config--record-section-notice section)
              (cond
               ((not (plist-get response :ok)) (loki-assistant-config--error response))
               ((eq (plist-get response :status) 202)
                (when-let* ((record (assoc id records)))
                  (setf (alist-get 'pending (cdr record)) t
                        (alist-get 'delete_pending (cdr record)) t
                        (alist-get 'validation_error (cdr record)) nil))
                "删除待确认")
               (t
                (setf (loki-assistant-config--record-section-records section)
                      (assoc-delete-all id records))
                (format "已删除 %s" id)))))
           (when (and (plist-get response :ok)
                      (equal id (loki-assistant-config--record-section-form-id section)))
             (let ((notice (loki-assistant-config--record-section-notice section)))
               (loki-assistant-config--record-edit section nil t)
               (setf (loki-assistant-config--record-section-notice section) notice)))
           (loki-assistant-config--record-render section)))))))

(defun loki-assistant-config--record-save (section)
  "保存 SECTION 当前编辑的单条记录。"
  (when (or loki-assistant-config--saving-all
            (loki-assistant-config--record-section-saving section))
    (user-error "请等待当前请求完成"))
  (loki-assistant-config--record-remember-form section)
  (let* ((meta (loki-assistant-config--record-section-metadata section))
         (record (loki-assistant-config--record-record-meta section))
         (single (alist-get 'single meta))
         (id-field (alist-get 'id_field record))
         (existing (loki-assistant-config--record-section-form-id section))
         (baseline (loki-assistant-config--record-section-form-baseline section))
         (inputs (loki-assistant-config--record-section-form section))
         (body (make-hash-table :test #'equal))
         fields)
    (dolist (field (append (alist-get 'fields record) nil))
      (let* ((key (alist-get 'key field))
             (input (string-trim (or (cdr (assoc key inputs)) "")))
             (before (string-trim (or (cdr (assoc key baseline)) ""))))
        (when (and (loki-assistant-config--record-allowed-field-p section field existing)
                   (or (not existing)
                       (and (not (equal key id-field)) (not (equal input before)))))
          (let ((value (if (and (not existing) (string-empty-p input))
                           (loki-assistant-config--record-default
                            (alist-get 'default_template field) fields)
                         input)))
            (when (and (eq (alist-get 'required field) t) (string-empty-p (or value "")))
              (user-error "%s不能为空" (alist-get 'label field)))
            (when value
              (push (cons key value) fields)
              (puthash key (if (and existing (string-empty-p value)) :null
                             (loki-assistant-config--parse-input field value))
                       body))))))
    (when (and existing (zerop (hash-table-count body)))
      (user-error "没有修改的字段"))
    (let* ((id (and (not single) (or existing (cdr (assoc id-field fields)))))
           (generate-id (and (not existing) (alist-get 'generate_id meta)))
           (append-to-list (and (not existing) (not generate-id)
                                (loki-assistant-config--unkeyed-list-p section)))
           (path (loki-assistant-config--record-data-path section (alist-get 'key record) id))
           (headers (append
                     (when existing '(("Content-Type" . "application/merge-patch+json")))
                     (when (and id (not existing)) '(("If-None-Match" . "*")))
                     (when (eq (alist-get 'requires_local_auth meta) t)
                       (loki-assistant-config--record-header section)))))
      (when id (remhash id-field body))
      (setf (loki-assistant-config--record-section-saving section) t
            (loki-assistant-config--record-section-notice section) nil)
      (loki-assistant-config--record-render section)
      (loki-assistant-request
       (cond (existing "PATCH") (generate-id "POST") (t "PUT")) path
       :headers headers
       :timeout (loki-assistant-config--record-timeout section)
       :body (if append-to-list
                 (vconcat (mapcar (lambda (entry) (or (cdr entry) (make-hash-table :test #'equal)))
                                  (loki-assistant-config--record-section-records section))
                          (vector body))
               body)
       :callback
       (lambda (response)
         (when (loki-assistant-config--record-alive-p section)
           (setf (loki-assistant-config--record-section-saving section) nil)
           (let* ((stored (plist-get response :data))
                  (value (alist-get 'value stored))
                  (id (if generate-id (alist-get 'instance stored) id)))
             (if (and (plist-get response :ok)
                      (if id
                          (and (equal (alist-get 'instance stored) id) (listp value))
                        (if single (listp value) (vectorp value))))
                 (progn
                   (if id
                       (setf (alist-get id (loki-assistant-config--record-section-records section)
                                        nil nil #'equal)
                             (if (equal (alist-get 'status stored) "pending")
                                 (cons '(pending . t) value)
                               value))
                     (let ((records (loki-assistant-config--record-records value record single)))
                       (when (and single (equal (alist-get 'status stored) "pending"))
                         (setf (alist-get "" records nil nil #'equal) (cons '(pending . t) value)))
                       (setf (loki-assistant-config--record-section-records section) records)))
                   (loki-assistant-config--record-edit section nil t))
               (loki-assistant-config--record-clear-rejected-fields section id response)
               (setf (loki-assistant-config--record-section-notice section)
                     (loki-assistant-config--error response))))
           (loki-assistant-config--record-render section)))))))

(defun loki-assistant-config--record-timeout (section)
  "读取 SECTION 的保存等待时间。"
  (or (alist-get 'save_timeout_seconds (loki-assistant-config--record-section-metadata section))
      loki-assistant-config-save-timeout))

(defun loki-assistant-config--record-insert (module item values &optional model)
  "按 ITEM 的结构元数据在当前页面渲染 MODULE 的配置记录。"
  (let* ((key (alist-get 'key item))
         (record (cons (cons 'key key)
                       (seq-remove (lambda (entry) (eq (cdr entry) :null))
                                   (loki-assistant-config--structure-metadata item))))
         (single (equal (loki-assistant-config--data-type item) "structure"))
         (data (loki-assistant-config--record-field key values))
         (section (cl-find-if
                   (lambda (section)
                     (and (equal module (loki-assistant-config--record-section-module section))
                          (equal key (alist-get 'key (loki-assistant-config--record-record-meta section)))))
                   loki-assistant-config--record-sections))
         (position (point)))
    (unless section
      (setq section (loki-assistant-config--record-create
                     :module module :buffer (current-buffer)))
      (push section loki-assistant-config--record-sections))
    (unless (loki-assistant-config--record-section-saving section)
      (setf (loki-assistant-config--record-section-notice section) nil))
    (widget-insert "\n")
    (setf (loki-assistant-config--record-section-model section) model
          (loki-assistant-config--record-section-metadata section)
          `((title . ,(alist-get 'name item)) (record . ,record) (single . ,single)
            (save_timeout_seconds . ,(alist-get 'save_timeout_seconds item))
            (requires_local_auth . ,(alist-get 'requires_local_auth item))
            (read_only . ,(alist-get 'read_only item))
            (mutable_key . ,(eq (alist-get 'mutable_key item) t))
            (create_fields . ,(alist-get 'create_fields item))
            (generate_id . ,(alist-get 'generate_id item)))
          (loki-assistant-config--record-section-start section) (copy-marker position)
          (loki-assistant-config--record-section-end section) (copy-marker position))
    (loki-assistant-config--record-set-data section data)
    (loki-assistant-config--record-render section)))

(defun loki-assistant-config--record-set-data (section data)
  "将 DATA 中的生效记录和待确认记录填入 SECTION。"
  (let* ((meta (loki-assistant-config--record-section-metadata section))
         (single (alist-get 'single meta))
         (records (loki-assistant-config--record-records
                   (alist-get 'value data) (alist-get 'record meta) single)))
    (dolist (pending (append (alist-get 'pending data) nil))
      (when-let* ((id (if single "" (alist-get 'key pending)))
                 (value (alist-get 'value pending)))
        (let ((error (alist-get 'message (alist-get 'error pending))))
          (setf (alist-get id records nil nil #'equal)
                (append (when error (list (cons 'validation_error error)))
                        (list (cons 'accepted (alist-get 'accepted pending))
                              (cons 'changed (alist-get 'changed pending)))
                        (when (equal (alist-get 'operation pending) "delete")
                          (list '(delete_pending . t)))
                        (cons '(pending . t) value))))))
    (when-let* ((renames (alist-get section loki-assistant-config--record-renames)))
      (let ((drafts (loki-assistant-config--record-section-drafts section)))
        (setf (alist-get section loki-assistant-config--record-renames nil t)
              (cl-loop for (id . candidate) in renames
                       for previous = (cdr (assoc id records))
                       when (and (not previous) (assoc candidate records) (gethash id drafts))
                       do (puthash candidate (gethash id drafts) drafts)
                       and do (remhash id drafts)
                       when (and (alist-get 'pending previous)
                                 (not (alist-get 'validation_error previous)))
                       collect (cons id candidate)))))
    (setf (loki-assistant-config--record-section-records section) records)))

(defvar-local loki-assistant-config--yaml-models nil)

(defun loki-assistant-config--yaml-key ()
  "返回当前 YAML 块行的键和其有效缩进。"
  (save-excursion
    (beginning-of-line)
    (when (looking-at "^\\([ ]*\\)\\(-[ ]+\\)?\\([[:alnum:]_-]+\\):\\(?:[ ]\\|$\\)")
      (list (match-string-no-properties 3)
            (+ (length (match-string 1)) (length (match-string 2)))))))

(defun loki-assistant-config--yaml-path ()
  "从 YAML 块结构定位当前行的配置路径。"
  (save-excursion
    (beginning-of-line)
    (let* ((current (loki-assistant-config--yaml-key))
           (limit (if current (cadr current) (1+ (current-indentation))))
           (path (when current (list (car current)))))
      (while (and (> limit 0) (= (forward-line -1) 0))
        (when-let* ((key (loki-assistant-config--yaml-key))
                    ((< (cadr key) limit)))
          (push (car key) path)
          (setq limit (cadr key))))
      path)))

(defun loki-assistant-config--yaml-reference (path models)
  "根据 YAML PATH 和 MODELS 返回命名类型引用。"
  (let* ((model (seq-find (lambda (entry) (equal (alist-get 'id entry) (nth 0 path))) models))
         (item (seq-find (lambda (entry) (equal (alist-get 'key entry) (nth 1 path)))
                         (alist-get 'items model)))
         (field (seq-find (lambda (entry) (equal (alist-get 'key entry) (nth 2 path)))
                          (alist-get 'fields (loki-assistant-config--structure-metadata item)))))
    (loki-assistant-config--field-reference (or field item))))

(defun loki-assistant-config--yaml-scalar ()
  "读取当前行的简单 YAML 标量。"
  (save-excursion
    (beginning-of-line)
    (when (looking-at "^[ ]*\\(?:-[ ]+\\)?[[:alnum:]_-]+:[ ]*\\(.+\\)$")
      (let ((text (string-trim (match-string-no-properties 1))))
        (cond
         ((string-match "^'\\(.*\\)'[ ]*\\(?:#.*\\)?$" text)
          (string-replace "''" "'" (match-string 1 text)))
         ((string-prefix-p "\"" text) (ignore-errors (json-parse-string text)))
         ((and (not (string-prefix-p "{" text)) (not (equal text "null")))
          (string-trim-right (replace-regexp-in-string "[ ]+#.*$" "" text))))))))

(defun loki-assistant-config--yaml-reference-options (reference)
  "从当前 YAML 缓冲区读取 REFERENCE 的记录候选。"
  (let* ((target (split-string (alist-get 'target reference) "\\."))
         (item (car (last target)))
         (key-field (alist-get 'key_field reference))
         (label-field (alist-get 'label_field reference))
         (heading (concat "^[ ]*" (regexp-quote item) ":[ ]*\\(?:#.*\\)?$"))
         records)
    (save-excursion
      (goto-char (point-min))
      (while (and (re-search-forward heading nil t)
                  (not (equal (loki-assistant-config--yaml-path) target))))
      (when (equal (loki-assistant-config--yaml-path) target)
        (let ((indent (current-indentation)) key label)
          (forward-line 1)
          (while (and (not (eobp))
                      (or (> (current-indentation) indent)
                          (looking-at (concat (make-string indent ?\s) "\\(?:-[ ]\\|#\\|$\\)"))))
            (when (looking-at "^[ ]*-[ ]+")
              (when key (push (list (cons 'key key) (cons 'label (or label key))) records))
              (setq key nil label nil))
            (let* ((path (loki-assistant-config--yaml-path))
                   (field (nth 2 path))
                   (suffix (nthcdr 3 path))
                   (value (loki-assistant-config--yaml-scalar)))
              (when (and (stringp value) (null suffix))
                (when (equal field key-field) (setq key value))
                (when (equal field label-field) (setq label value))))
            (forward-line 1))
          (when key (push (list (cons 'key key) (cons 'label (or label key))) records)))))
    (nreverse records)))

(defun loki-assistant-config--yaml-completion ()
  "为本机 YAML 配置中的命名类型提供光标补全。"
  (when-let* ((reference (loki-assistant-config--yaml-reference
                          (loki-assistant-config--yaml-path)
                          loki-assistant-config--yaml-models))
              (definition (loki-assistant-config--type-definition
                           loki-assistant-config--yaml-models reference))
              (line-start (line-beginning-position))
              (start (save-excursion
                       (when (re-search-backward "[][,:]\\|^[ ]*-[ ]+" line-start t)
                         (goto-char (match-end 0))
                         (skip-chars-forward " \t" (line-end-position))
                         (point))))
              ((<= start (point))))
    (let* ((records (alist-get 'reference definition))
           (choices (if records
                        (loki-assistant-config--candidate-labels
                         (loki-assistant-config--yaml-reference-options records) nil)
                      (loki-assistant-config--enum-choices definition)))
           (marker (copy-marker start))
           (end (save-excursion
                  (skip-chars-forward "^,]#\n")
                  (skip-chars-backward " \t" start)
                  (point))))
      (when choices
        (list start end choices :exclusive 'no
              :exit-function
              (lambda (label status)
                (when (eq status 'finished)
                  (when-let* ((key (cdr (assoc label choices)))
                              ((marker-position marker)))
                    (unless (equal label key)
                      (let ((finish (+ marker (length label))))
                        (when (and (<= finish (point-max))
                                   (equal label (buffer-substring-no-properties marker finish)))
                          (delete-region marker finish)
                          (goto-char marker)
                          (insert (if (string-match-p "^[[:alnum:]_-]+$" key)
                                      key (json-encode-string key)))))))
                (set-marker marker nil))))))))

(defun loki-assistant-config--yaml-tab ()
  "在已声明的 YAML 值位置补全，否则缩进。"
  (interactive)
  (unless (and (loki-assistant-config--yaml-completion) (completion-at-point))
    (indent-for-tab-command)))

(define-minor-mode loki-assistant-config-yaml-completion-mode
  "为 Loki Assistant 的 YAML 配置提供模型补全。"
  :lighter nil
  :keymap (let ((map (make-sparse-keymap)))
            (define-key map (kbd "TAB") #'loki-assistant-config--yaml-tab)
            (define-key map (kbd "<tab>") #'loki-assistant-config--yaml-tab)
            map)
  (if loki-assistant-config-yaml-completion-mode
      (let ((buffer (current-buffer)))
        (add-hook 'completion-at-point-functions #'loki-assistant-config--yaml-completion nil t)
        (loki-assistant-request
         "GET" "/meta"
         :callback (lambda (response)
                     (when (and (buffer-live-p buffer) (plist-get response :ok))
                       (with-current-buffer buffer
                         (when loki-assistant-config-yaml-completion-mode
                           (setq loki-assistant-config--yaml-models
                                 (append (alist-get 'modules (plist-get response :data)) nil))))))))
    (remove-hook 'completion-at-point-functions #'loki-assistant-config--yaml-completion t)))

(defun loki-assistant-config--maybe-enable-yaml-completion ()
  "在打开 Loki Assistant 配置文件时启用模型补全。"
  (when (and buffer-file-name
             (equal (expand-file-name buffer-file-name) (expand-file-name "~/.assistant/config.yml")))
    (loki-assistant-config-yaml-completion-mode 1)))

(add-hook 'find-file-hook #'loki-assistant-config--maybe-enable-yaml-completion)

(provide 'loki-assistant-config)
;;; loki-assistant-config.el ends here
