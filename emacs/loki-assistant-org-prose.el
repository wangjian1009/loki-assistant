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

(defconst loki-assistant-org-prose--invalid-utf8
  "[^\x0-\xd7ff\xe000-\x10ffff]+"
  "匹配不能表示为 Unicode 标量的连续字符，包括 Emacs 保留的原始字节。")

(defun loki-assistant-org-prose--utf8-edits ()
  "扫描当前缓冲区，按位置倒序返回待确认的 UTF-8 修复。"
  (save-excursion
    (goto-char (point-min))
    (let ((case-fold-search nil) edits)
      (unless enable-multibyte-characters
        (when (re-search-forward "[^[:ascii:]]" nil t)
          (user-error "第 %d 行含未解码的字节，请先按原文件编码重新打开"
                      (line-number-at-pos))))
      (while (re-search-forward loki-assistant-org-prose--invalid-utf8 nil t)
        ;; 原始字节中可能含有完整的 UTF-8 序列，先还原这些字符。
        (let* ((beg (match-beginning 0))
               (end (match-end 0))
               (bytes (encode-coding-string (match-string-no-properties 0) 'utf-8-unix))
               (decoded (decode-coding-string bytes 'utf-8-unix))
               (replacement (and (not (string-match-p loki-assistant-org-prose--invalid-utf8
                                                      decoded))
                                 (equal bytes (encode-coding-string decoded 'utf-8-unix))
                                 decoded)))
          (push (list beg end replacement) edits)))
      edits)))

(defun loki-assistant-org-prose--confirm-utf8 (edits recode)
  "在本机预览 EDITS，确认是否修复字符并按 RECODE 切换保存编码。"
  (when noninteractive
    (user-error "发现编码问题，请交互执行排版命令确认修复"))
  (with-temp-buffer-window (generate-new-buffer-name "*Org UTF-8 检查*") nil
      (lambda (window _)
        (if (seq-some (lambda (edit) (null (nth 2 edit))) edits)
            (user-error "有字节无法无损还原，已停止排版。请查看 UTF-8 检查结果")
          (unwind-protect
              (yes-or-no-p "确认应用预览中的编码修改并继续排版？")
            (quit-window t window))))
    (princ "取消将保留原文、保存编码和排版。\n")
    (when recode
      (princ (format "保存编码将从 %s 改为 UTF-8，保留换行方式。\n"
                     buffer-file-coding-system)))
    (when edits
      (princ (format "发现 %d 处异常。遇到无法还原的字节时，保留全文并停止排版。\n\n"
                     (length edits)))
      (save-excursion
        (goto-char (point-min))
        (let ((line 1))
          (dolist (edit (reverse edits))
            (setq line (+ line (count-matches "\n" (point) (car edit))))
            (goto-char (car edit))
            (let ((bytes (encode-coding-string
                          (buffer-substring-no-properties (point) (cadr edit)) 'utf-8-unix)))
              (princ (format "第 %d 行，第 %d 列    %s  →  %s\n"
                             line (1+ (current-column))
                             (mapconcat (lambda (byte) (format "%02X" byte)) bytes " ")
                             (if (nth 2 edit)
                                 (prin1-to-string (nth 2 edit))
                               "无法无损还原，请核对原编码或备份"))))))))))

(defun loki-assistant-org-prose--layout-edits (width)
  "计算当前 Org 缓冲区按 WIDTH 排版的修改。"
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
    edits))

(defun loki-assistant-org-prose--apply-edits (edits)
  "按从后到前的顺序应用 EDITS。"
  (dolist (edit edits)
    (goto-char (car edit))
    (delete-region (car edit) (cadr edit))
    (insert (nth 2 edit))))

;;;###autoload
(defun loki-assistant-format-org-prose (&optional width)
  "整理当前 Org 缓冲区的标题空行和中文正文。
先检查全文的 UTF-8 字符和保存编码。发现异常时先预览，确认后才修改。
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
      (let* ((tick (buffer-chars-modified-tick))
             (coding buffer-file-coding-system)
             (recode (not (memq (coding-system-base coding) '(utf-8 utf-8-with-signature))))
             (repairs (loki-assistant-org-prose--utf8-edits)))
        (if (and (or recode repairs)
                 (not (save-current-buffer
                        (loki-assistant-org-prose--confirm-utf8 repairs recode))))
            (progn (message "已取消，未修改正文或编码") 0)
          (unless (and (= tick (buffer-chars-modified-tick))
                       (eq coding buffer-file-coding-system))
            (user-error "预览期间正文或编码发生变化，请重新执行排版"))
          (let ((count (length repairs)))
            (atomic-change-group
              (loki-assistant-org-prose--apply-edits repairs)
              ;; 修复可能改变字符数，按修复后的实际位置计算排版。
              (let ((layout (loki-assistant-org-prose--layout-edits width)))
                (loki-assistant-org-prose--apply-edits layout)
                (setq count (+ count (length layout))))
              (when recode
                (set-buffer-file-coding-system 'utf-8)
                (setq count (1+ count))))
            (when (called-interactively-p 'interactive)
              (message (if (zerop count) "编码和排版均符合要求" "已整理 Org 正文，请检查后保存")))
            count))))))

(provide 'loki-assistant-org-prose)
;;; loki-assistant-org-prose.el ends here
