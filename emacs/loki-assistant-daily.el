;;; loki-assistant-daily.el --- 本地读取和保存 Org-roam 日记 -*- lexical-binding: t; -*-

(require 'cl-lib)
(require 'json)
(require 'org-capture)
(require 'org-roam-dailies)

(defvar org-roam-db-update-on-save)
(declare-function org-roam-dailies--capture "org-roam-dailies" (time &optional goto keys))
(declare-function org-roam-dailies--list-files "org-roam-dailies" (&rest extra-files))
(autoload 'loki-assistant-daily-read-block "loki-assistant-daily-blocks")
(autoload 'loki-assistant-daily-read-blocks "loki-assistant-daily-blocks")
(autoload 'loki-assistant-daily-update-block "loki-assistant-daily-blocks")
(define-error 'loki-assistant-daily-conflict "日记有冲突的修改" 'user-error)

(defconst loki-assistant-daily--search-program
  (expand-file-name "../dist/org-daily"
                    (file-name-directory (or load-file-name buffer-file-name))))

(defun loki-assistant-daily-search-stream (filters on-row on-done)
  "通过 org-daily 异步查询 FILTERS，返回可取消的进程。
ON-ROW 接收每个完整 JSONL 对象。ON-DONE 接收 nil 或失败条件。"
  (let* ((root (loki-assistant-daily-directory))
         (installed (expand-file-name "~/.local/bin/org-daily"))
         (program (or (and (file-executable-p installed) installed)
                      (executable-find "org-daily")
                      loki-assistant-daily--search-program))
         (pending "")
         failure
         stderr)
    (if (not (file-exists-p root))
        (progn (funcall on-done nil) nil)
      (setq stderr (generate-new-buffer " *org-daily stderr*"))
      (condition-case err
          (make-process
           :name "org-daily-search"
           :command (append (list program "--dir" root "--format" "jsonl") filters)
           :connection-type 'pipe :coding 'utf-8-unix :noquery t :stderr stderr
           :filter
           (lambda (process chunk)
             (when (not failure)
               (condition-case err
                   (let ((lines (split-string (concat pending chunk) "\n")))
                     (setq pending (car (last lines)))
                     (dolist (line (butlast lines))
                       (funcall on-row (json-parse-string line :object-type 'alist :null-object nil))))
                 (error
                  (setq failure err)
                  (delete-process process)))))
           :sentinel
           (lambda (process _event)
             (when (memq (process-status process) '(exit signal failed))
               (kill-buffer stderr)
               (funcall on-done
                        (or failure
                            (unless (and (eq (process-status process) 'exit)
                                         (memq (process-exit-status process) '(0 1))
                                         (equal pending ""))
                              '(error "org-daily 查询失败")))))))
        (error
         (kill-buffer stderr)
         (funcall on-done err)
         nil)))))

(defun loki-assistant-daily-directory ()
  "返回本机日记目录。"
  (let ((root (expand-file-name org-roam-dailies-directory org-roam-directory)))
    (when (file-remote-p root)
      (user-error "日记目录须位于本机"))
    root))

(defun loki-assistant-daily-files ()
  "返回当前 Org-roam 知识库的日记文件。"
  (when (file-directory-p (loki-assistant-daily-directory))
    (org-roam-dailies--list-files)))

(defun loki-assistant-daily-read-file (file read)
  "读取按其他方式定位的已保存日记 FILE，在临时 Org 缓冲区调用 READ。"
  (with-temp-buffer
    (insert-file-contents file)
    (delay-mode-hooks (org-mode))
    (goto-char (point-min))
    (funcall read)))

(defun loki-assistant-daily-check-buffer (buffer fail)
  "确认 BUFFER 已保存且与磁盘一致，冲突时调用 FAIL。"
  (when (and buffer
             (or (buffer-modified-p buffer)
                 (not (verify-visited-file-modtime buffer))))
    (funcall fail 'conflict)))

(defun loki-assistant-daily-edit-file (file edit &optional fail keep-buffer)
  "在已定位的日记 FILE 中执行 EDIT，原子保存后返回其结果。
遇到未保存或并发修改时调用 FAIL，参数为 conflict。
KEEP-BUFFER 非空时保留新打开的日记缓冲区。"
  (let* ((visiting (org-find-base-buffer-visiting file))
         (enable-local-variables nil)
         (enable-local-eval nil)
         (org-roam-db-update-on-save nil)
         (conflict (lambda (&rest _)
                     (when fail (funcall fail 'conflict))
                     (signal 'loki-assistant-daily-conflict nil)))
         (buffer (or visiting (find-file-noselect file))))
    (unwind-protect
        (with-current-buffer buffer
          (loki-assistant-daily-check-buffer buffer conflict)
          (org-with-wide-buffer
           (save-excursion
             (cl-letf (((symbol-function 'ask-user-about-lock) conflict)
                       ((symbol-function 'ask-user-about-supersession-threat) conflict))
               (atomic-change-group
                 (prog1 (funcall edit)
                   (when (buffer-modified-p)
                     (unless (verify-visited-file-modtime buffer) (funcall conflict))
                     (save-buffer))))))))
      (unless (or visiting keep-buffer)
        (with-current-buffer buffer
          (set-buffer-modified-p nil))
        (kill-buffer buffer)))))

(defun loki-assistant-daily-capture (key prepare fail &optional time expected-name)
  "使用模板 KEY 将条目写入 TIME 对应的日记，默认使用当天。
在占位标题上调用 PREPARE 填充内容，失败时通过 FAIL 报告原因。
EXPECTED-NAME 非空时，目标须为此名称且尚未创建。返回已保存的日记路径。"
  (let* ((template (assoc key org-roam-dailies-capture-templates))
         (target (plist-get (nthcdr 4 template) :target))
         (root (file-name-as-directory
                (file-truename (loki-assistant-daily-directory))))
         (get-buffer (symbol-function 'org-capture-target-buffer))
         (org-capture-entry nil)
         (org-capture-plist nil)
         (org-capture-after-finalize-hook org-capture-after-finalize-hook)
         (org-capture-link-is-already-stored t)
         (org-store-link-plist nil)
         (org-roam-db-update-on-save nil)
         (enable-local-variables nil)
         (enable-local-eval nil)
         file buffer visiting capture-buffer change-group prepared saved)
    (unless (memq (car-safe target) '(file file+head file+olp file+head+olp file+datetree))
      (funcall fail 'template))
    (let ((org-roam-dailies-capture-templates
           `(("l" "日记" entry "* 日记条目"
              :target ,(copy-tree target) :empty-lines-before 1 :immediate-finish t :no-save t
              :prepare-finalize
              ,(lambda ()
                 (setq capture-buffer (current-buffer))
                 (save-excursion
                   (goto-char (point-min))
                   (org-back-to-heading t)
                   (funcall prepare)
                   (setq prepared t)))))))
      (save-window-excursion
        (unwind-protect
            (progn
              (cl-letf (((symbol-function 'org-capture-target-buffer)
                         (lambda (path)
                           (unless (string-prefix-p root (file-truename path))
                             (funcall fail 'template))
                           (setq visiting (org-find-base-buffer-visiting path))
                           (when expected-name
                             (unless (equal (file-name-nondirectory path) expected-name)
                               (funcall fail 'template))
                             (when (or visiting (file-exists-p path) (file-symlink-p path))
                               (funcall fail 'conflict)))
                           (loki-assistant-daily-check-buffer visiting fail)
                           (make-directory (file-name-directory path) t)
                           (setq file path
                                 buffer (funcall get-buffer path)
                                 change-group (prepare-change-group buffer))
                           (activate-change-group change-group)
                           buffer)))
                (if time (org-roam-dailies--capture time nil "l")
                  (org-roam-dailies-capture-today nil "l")))
              (with-current-buffer buffer
                (unless prepared
                  (funcall fail 'save))
                (save-buffer))
              (accept-change-group change-group)
              (setq saved t))
          (unless saved
            (when (buffer-live-p capture-buffer) (kill-buffer capture-buffer))
            (when change-group (cancel-change-group change-group))
            (when (and (buffer-live-p buffer) (not visiting)) (kill-buffer buffer))))))
    (unless (and file (file-regular-p file))
      (funcall fail 'save))
    file))

(provide 'loki-assistant-daily)
;;; loki-assistant-daily.el ends here
