;;; loki-assistant-org-prose.el --- 整理 Org 中文正文 -*- lexical-binding: t; -*-

;;; Code:

(require 'org)
(require 'org-element)
(require 'subr-x)

(defconst loki-assistant-org-prose--text-start
  "[A-Za-zＡ-Ｚａ-ｚ\u3400-\u9fff“‘「『（《〈【]"
  "中文正文或正文续行可用的起始字符。")

(defun loki-assistant-org-prose--gap-start (position)
  "返回 POSITION 所在行之前连续空白行的起点。"
  (save-excursion
    (goto-char position)
    (while (and (not (bobp))
                (save-excursion
                  (forward-line -1)
                  (looking-at-p "[ \t]*$")))
      (forward-line -1))
    (point)))

(defun loki-assistant-org-prose--breaks (text width)
  "返回 TEXT 中按 WIDTH 个显示列折行的位置。"
  (when (and (> width 0) (> (string-width text) width))
    (let ((start 0) (previous 0) (scan 0) breaks)
      (while (string-match "\\(?:[。！？]\\|……\\)+[”’」』）》】〕]*" text scan)
        (setq scan (match-end 0))
        (when (and (< scan (length text))
                   (string-match-p loki-assistant-org-prose--text-start
                                   (substring text scan (1+ scan))))
          (when (and (> previous start)
                     (> (string-width (substring text start scan)) width))
            (push previous breaks)
            (setq start previous))
          (setq previous scan)))
      (when (and (> previous start)
                 (> (string-width (substring text start)) width))
        (push previous breaks))
      (nreverse breaks))))

(defun loki-assistant-org-prose--paragraph-edits (paragraph width)
  "计算 PARAGRAPH 周围的空行及正文按 WIDTH 折行的修改。"
  (let* ((begin (org-element-property :contents-begin paragraph))
         (end (org-element-property :contents-end paragraph))
         (section (org-element-parent paragraph))
         (heading (org-element-parent section))
         edits)
    (when (and begin end (eq (org-element-type section) 'section))
      (save-excursion
        (goto-char begin)
        (when (and (= begin (line-beginning-position))
                   (= begin (org-element-property :begin paragraph)))
          (let ((eol (line-end-position))
                (gap (loki-assistant-org-prose--gap-start begin)))
            (when (and (org-element-type-p heading 'headline)
                       (= gap (save-excursion
                                (goto-char (org-element-property :begin heading))
                                (line-beginning-position 2)))
                       (not (equal (buffer-substring-no-properties gap begin) "\n")))
              (push (list gap begin "\n") edits))
            (when (<= end (1+ eol))
              (let* ((line (buffer-substring-no-properties begin eol))
                     (text (string-trim-right line "[ \t]+")))
                ;; 只折行没有 Org 行内标记或原始字节的中文单行段落。
                (when (and (string-match-p
                            (concat "\\`" loki-assistant-org-prose--text-start) text)
                           (string-match-p "[\u3400-\u9fff]" text)
                           (not (string-match-p "[][<>\\\\=~*/_+@#|\x3fff80-\x3fffff]" text)))
                  (dolist (break (loki-assistant-org-prose--breaks text width))
                    (push (list (+ begin break) (+ begin break) "\n") edits))
                  (when (< (length text) (length line))
                    (push (list (+ begin (length text)) eol "") edits)))))))))
    edits))

;;;###autoload
(defun loki-assistant-format-org-prose (&optional width)
  "整理当前 Org 缓冲区的标题空行和中文正文。
相邻正文与标题之间使用一个空行，已有段落边界和场景留白保留。
中文单行段落按句末标点折行，WIDTH 默认为 120 个显示列。
用前缀参数可指定 WIDTH，0 只整理空行和段尾空白。
将修改留在缓冲区，供检查、撤销或按常规方式保存。"
  (interactive (list (when current-prefix-arg (read-number "折行列数（0 不折行）：" 120))))
  (unless (derived-mode-p 'org-mode)
    (user-error "请在 Org 缓冲区中整理正文"))
  (setq width (or width 120))
  (unless (and (integerp width) (>= width 0))
    (user-error "折行列数必须为非负整数"))
  (barf-if-buffer-read-only)
  (save-excursion
    (save-restriction
      (widen)
      (let (edits)
        (org-element-map (org-element-parse-buffer 'element) '(headline paragraph)
          (lambda (element)
            (if (eq (org-element-type element) 'headline)
                (let* ((begin (org-element-property :begin element))
                       (gap (loki-assistant-org-prose--gap-start begin)))
                  (unless (or (= gap (point-min))
                              (equal (buffer-substring-no-properties gap begin) "\n"))
                    (push (list gap begin "\n") edits)))
              (setq edits (nconc (loki-assistant-org-prose--paragraph-edits element width)
                                 edits)))))
        (atomic-change-group
          (dolist (edit edits)
            (goto-char (car edit))
            (delete-region (car edit) (cadr edit))
            (insert (nth 2 edit))))
        (when (called-interactively-p 'interactive)
          (message (if edits "已整理 Org 正文，可以检查后保存" "Org 正文格式已符合规则")))
        (length edits)))))

(provide 'loki-assistant-org-prose)
;;; loki-assistant-org-prose.el ends here
