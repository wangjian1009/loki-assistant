;;; ob-hledger.el --- Org-Babel support for hledger -*- lexical-binding: t; -*-

;; This file is not part of GNU Emacs.

;; GNU Emacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; GNU Emacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with GNU Emacs.  If not, see <http://www.gnu.org/licenses/>.

;;; Commentary:

;; 用 Org-Babel 执行 hledger 源代码块。
;;
;; Based on ob-hledger.el by Simon Michael.
;; Based on ob-ledger.el.
;;
;; 块体为空时，hledger 使用默认账本文件（LEDGER_FILE 等）。
;; 块体中行首的 include 行会改写为以所在 org 文件目录为基准的绝对路径，
;; 避免相对临时目录解析失败；注释行和缩进行不改写。
;; :results table 要求命令行携带 -O csv，CSV 输出解析为 org 表格。
;; hledger 非零退出时报错，附带进程输出。

;;; Code:

(require 'ob)
(require 'cl-lib)
(require 'subr-x)

(defvar org-babel-default-header-args:hledger
  '((:results . "output") (:cmdline . "bal"))
  "执行 hledger 源代码块的默认头参数。")

(defun ob-hledger--expand-includes (body dir)
  "把 BODY 中行首 include 的路径改写为基于 DIR 的绝对路径。
只匹配以 include 开头的行；注释行和缩进行保持不变。"
  (replace-regexp-in-string
   "^include[ \t]+[^ \t\n].*"
   ;; save-match-data：string-trim 内部用 string-match，会污染 match data，
   ;; 导致 replace-regexp-in-string 组装时替换区间错乱。
   (lambda (match)
     (save-match-data
       (concat "include "
               (expand-file-name (string-trim (substring match (length "include")))
                                 dir))))
   body nil t))

(defun ob-hledger--parse-csv-line (line)
  "解析 CSV 行 LINE，返回字段列表；支持双引号包裹字段和 \"\" 转义。"
  (let ((fields nil)
        (field nil)
        (in-quotes nil)
        (rest (append line nil)))
    (while rest
      (let ((c (pop rest)))
        (cond
         (in-quotes
          (if (eq c ?\")
              (if (eq (car rest) ?\")
                  (progn (push c field) (pop rest))
                (setq in-quotes nil))
            (push c field)))
         ((eq c ?\") (setq in-quotes t))
         ((eq c ?,)
          (push (apply #'string (nreverse field)) fields)
          (setq field nil))
         (t (push c field)))))
    (push (apply #'string (nreverse field)) fields)
    (nreverse fields)))

(defun ob-hledger--csv-to-table (output)
  "把 hledger 的 CSV 输出 OUTPUT 转为行列表，交由 org-babel 格式化为表格。"
  (mapcar #'ob-hledger--parse-csv-line
          (split-string (string-trim-right output) "\n" t)))

(defun ob-hledger--split-command-line (command-line)
  "把 COMMAND-LINE 拆成参数，并保留正则中的 OR 字符。
`split-string-shell-command' 会把未加引号的 `|' 当作 shell 管道，
这会破坏 hledger 账户查询中的正则 OR 表达式。这里仅处理参数分隔、
单引号、双引号和反斜杠转义，不解释 shell 运算符。"
  (let ((length (length command-line))
        (index 0)
        (args nil)
        (field nil)
        (quote nil)
        (escaped nil))
    (cl-labels
        ((finish-field ()
           (when field
             (push (apply #'string (nreverse field)) args)
             (setq field nil))))
      (while (< index length)
        (let ((char (aref command-line index)))
          (cond
           (escaped
            (push char field)
            (setq escaped nil))
           ((and quote (eq char quote))
            (setq quote nil))
           ((and quote (eq quote ?\") (eq char ?\\))
            (setq escaped t))
           (quote
            (push char field))
           ((eq char ?\\)
            (setq escaped t))
           ((or (eq char ?\') (eq char ?\"))
            (setq quote char))
           ((memq char '(?\s ?\t ?\n))
            (finish-field))
           (t
            (push char field))))
        (setq index (1+ index)))
      (when escaped
        (push ?\\ field))
      (finish-field)
      (nreverse args))))

(defun org-babel-execute:hledger (body params)
  "按头参数 PARAMS 执行 hledger 源代码块 BODY。
该函数由 `org-babel-execute-src-block' 调用。"
  (let* ((result-params (or (alist-get :result-params params)
                            (split-string (or (alist-get :results params) ""))))
         (table-p (member "table" result-params))
         (args (ob-hledger--split-command-line (or (alist-get :cmdline params) ""))))
    (when (and table-p
               (not (or (member "--output-format=csv" args)
                        (equal (cadr (member "-O" args)) "csv")
                        (equal (cadr (member "--output-format" args)) "csv"))))
      (user-error ":results table 要求命令行携带 -O csv"))
    (let ((in-file (unless (string-empty-p body) (org-babel-temp-file "hledger-")))
          (coding-system-for-read 'utf-8-unix)
          (coding-system-for-write 'utf-8-unix))
      (unwind-protect
          (progn
            (when in-file
              (let ((dir default-directory))
                (with-temp-file in-file
                  (insert (ob-hledger--expand-includes body dir) "\n")))
              (setq args (append (list "-f" (org-babel-process-file-name in-file t)) args)))
            (with-temp-buffer
              (let ((exit-code (apply #'process-file "hledger" nil (buffer-name) nil args))
                    (output (buffer-string)))
                (unless (eq exit-code 0)
                  (error "hledger 执行失败（exit %s）：%s" exit-code (string-trim output)))
                (if table-p
                    (org-babel-reassemble-table
                     (ob-hledger--csv-to-table output)
                     (org-babel-pick-name (alist-get :colname-names params) "columns")
                     (org-babel-pick-name (alist-get :rowname-names params) "rows"))
                  output))))
        (when in-file (delete-file in-file))))))

(defun org-babel-prep-session:hledger (_session _params)
  "hledger 不支持 session。"
  (error "hledger 不支持会话"))

(provide 'ob-hledger)

;;; ob-hledger.el ends here
