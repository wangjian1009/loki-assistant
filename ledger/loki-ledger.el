;;; loki-ledger.el --- hledger 账户价值查询 -*- lexical-binding: t; -*-

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(defgroup loki-ledger nil
  "hledger 账户查询与账单操作。"
  :group 'applications)

(defcustom loki-ledger-journal-directory "~/workspace/org-roam/finance/ledger/"
  "存放按年份命名的 hledger 账本的目录。"
  :type 'directory)

(cl-defun loki-ledger-calc (account year &optional measure &key prefix journal-dir)
  "查询 YEAR 年账本中 ACCOUNT 的余额，返回供 Org 表格使用的文本。
PREFIX 非空时将其加在账户名前。JOURNAL-DIR 可指定账本目录。
ACCOUNT 以 @lots 结尾时汇总匹配账户，MEASURE 为 :cost 时查批次成本，否则查市值。
普通查询默认取市值，/gain 查询损益，/cost 查询成本合计。
以 tag: 开头的查询传入 :cost 时，汇总当年由无该标签的现金账户投入的金额。
债务和收入账户的余额反转符号。"
  (let* ((tag-cost-p (and (eq measure :cost) (string-prefix-p "tag:" account)))
         (lots-p (string-suffix-p "@lots" account))
         (account (string-remove-suffix "@lots" account))
         (account (if (or tag-cost-p (null prefix) (string-empty-p prefix))
                      account
                    (concat prefix ":" account)))
         (suffix-start (unless (or tag-cost-p lots-p) (string-match "/" account)))
         (mode (when suffix-start
                 (string-trim (substring account (1+ suffix-start)))))
         (account (if suffix-start (string-trim (substring account 0 suffix-start)) account))
         (cost-p (if lots-p (eq measure :cost) (equal mode "cost")))
         (journal (expand-file-name (format "%s.ledger" year)
                                    (or journal-dir loki-ledger-journal-directory)))
         (depth (1+ (cl-count ?: account)))
         (args (if tag-cost-p
                   (let* ((tag-name (car (split-string account "=")))
                          (name (substring tag-name (length "tag:")))
                          (tag-name (if (string-match-p "\\`[[:alnum:]_-]+\\'" name)
                                        (concat "tag:^" name "$")
                                      tag-name))
                          (query (concat tag-name (substring account
                                                            (or (string-search "=" account)
                                                                (length account)))))
                          (funding (format "any:(acct:\"^资产:(现金|资金)(:|$)\" AND amt:<0 AND NOT %S)"
                                           (concat tag-name "=."))))
                     (list "-f" journal "bal" query "-p" (format "%s" year)
                           "-R" "--value=transacted" "-O" "tsv" funding
                           "not:desc:^开户$" "not:desc:^期初余额$"))
                 (list "-f" journal "bal" account (format "-%d" depth) "-O" "csv"
                       (cond (cost-p "-B")
                             ((equal mode "gain") "--gain")
                             (t "--value=now")))))
         (lines (with-temp-buffer
                  (let* ((coding-system-for-read 'utf-8-unix)
                         (coding-system-for-write 'utf-8-unix)
                         (status (apply #'call-process "hledger" nil t nil args))
                         (output (buffer-string)))
                    (unless (eq status 0)
                      (error "hledger 执行失败（exit %s）：%s" status (string-trim output)))
                    (split-string output "\n" t))))
         ;; 投入、批次成本和估值从合计行读取，以涵盖命中的多个账户。
         (line (if (or tag-cost-p lots-p cost-p) (car (last lines)) (nth 1 lines)))
         (value (or (and line (nth 1 (split-string line (if tag-cost-p "\t" ",")))) "")))
    (if (string-match "\\(-?[0-9.]+\\)\\s-*¥?" value)
        (let ((amount (match-string 1 value)))
          (cond
           ((not (or (string-prefix-p "债务:" account)
                     (string-prefix-p "收入:" account)))
            amount)
           ((string-prefix-p "-" amount) (substring amount 1))
           ((string= amount "0") amount)
           (t (concat "-" amount))))
      value)))

(autoload 'loki-ledger-roi "loki-ledger-investment")

(require 'loki-ledger-mode)

(provide 'loki-ledger)

;;; loki-ledger.el ends here
