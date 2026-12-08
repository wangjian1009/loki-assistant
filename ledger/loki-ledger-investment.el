;;; loki-ledger-investment.el --- 投资项目分析 -*- lexical-binding: t; -*-

(require 'dom)
(require 'json)
(require 'org-table)
(require 'rx)
(require 'loki-ledger-bill)
(require 'loki-ledger-cash-flow)

(defconst loki-ledger--investment-accounts "acct:^资产:(债券|权益|商品)(:|$)")
(defconst loki-ledger--investment-fees
  '("支出:提升性:理财:投资" "支出:维持性:其他:服务费"))
(defvar loki-ledger--investment-results nil)

(defun loki-ledger--investment-json (journal command &rest args)
  "运行 hledger COMMAND 并读取 JSON。"
  (json-parse-string
   (apply #'loki-ledger--bill-process journal "hledger" "-f" "-" command "-O" "json" args)
   :object-type 'alist :array-type 'list :null-object nil))

(defun loki-ledger--investment-context ()
  "返回当前年度账单、估值日、截止日和年份。"
  (let* ((year (or (loki-ledger--bill-year) (user-error "请在年度账单里重算投资报表")))
         (zone (* 8 3600))
         (today (format-time-string "%F" nil zone))
         (year-end (concat year "-12-31"))
         (date (if (string< year-end today) year-end today))
         (time (date-to-time (concat date "T00:00:00+08:00")))
         (end (format-time-string "%F" (time-add time (days-to-time 1)) zone))
         (org-babel-expand-noweb-references--cache nil)
         (org-babel-expand-noweb-references--cache-buffer nil)
         (org-babel-noweb-error-all-langs t))
    (list (org-with-wide-buffer
            (condition-case nil
                (loki-ledger--bill-journal year)
              (error
               (let ((org-element-use-cache nil)
                     (org-babel-expand-noweb-references--cache nil)
                     (org-babel-expand-noweb-references--cache-buffer nil))
                 (loki-ledger--bill-journal year)))))
          date end year)))

(defun loki-ledger--investment-yuan (amounts account)
  "加总 AMOUNTS 的人民币金额，遇到其他币种时报出 ACCOUNT。"
  (cl-loop for amount in amounts
           for quantity = (loki-ledger--cash-flow-quantity amount)
           unless (or (equal (alist-get 'acommodity amount) "¥") (zerop quantity))
           do (user-error "%s 缺少 %s 的人民币价格" account (alist-get 'acommodity amount))
           sum quantity))

(defun loki-ledger--investment-balances (journal end valuation)
  "读截至 END 前的持仓，用 VALUATION 指定估值方式。"
  (mapcar (lambda (row) (cons (car row) (nth 3 row)))
          (car (loki-ledger--investment-json
                journal "bal" "--real" "--flat" "--no-total" "-e" end
                valuation loki-ledger--investment-accounts))))

(defun loki-ledger--investment-regexp (query)
  "把项目列的 hledger 账户正则转换为 Emacs 正则。"
  (let* ((query (replace-regexp-in-string (regexp-quote "\\vert") "|" query t t))
         (query (string-remove-prefix "acct:" query))
         (index 0) in-class parts)
    (while (< index (length query))
      (let ((char (aref query index)))
        (push
         (cond
          ((and (= char ?\\) (< (1+ index) (length query)))
           (let ((next (aref query (cl-incf index))))
             (if (and (not in-class) (memq next '(?\( ?\) ?| ?{ ?})))
                 (string next)
               (string char next))))
          ((= char ?\[) (setq in-class t) (string char))
          ((= char ?\]) (setq in-class nil) (string char))
          ((and (not in-class) (memq char '(?\( ?\) ?| ?{ ?}))) (string ?\\ char))
          (t (string char)))
         parts))
      (cl-incf index))
    (let ((regexp (apply #'concat (nreverse parts))))
      (string-match-p regexp "")
      regexp)))

(defun loki-ledger--investment-sales (postings)
  "返回 POSTINGS 的卖出账户及已实现毛收益。"
  (cl-loop for (account . amounts) in postings
           append
           (cl-loop for amount in amounts
                    for quantity = (loki-ledger--cash-flow-quantity amount)
                    for unit-basis = (alist-get 'cbCost (alist-get 'acostbasis amount))
                    when (and (< quantity 0) (alist-get 'acost amount)
                              (not (equal "¥" (alist-get 'acommodity amount))))
                    collect
                    (cons account
                          (and (equal "¥" (alist-get 'acommodity unit-basis))
                               (equal "¥" (alist-get 'acommodity
                                                     (alist-get 'contents (alist-get 'acost amount))))
                               (- (* quantity (loki-ledger--cash-flow-quantity unit-basis))
                                  (loki-ledger--cash-flow-amount amount "¥")))))))

(defun loki-ledger--investment-xirr (journal end date accounts)
  "返回 ACCOUNTS 截至 DATE 的 hledger 持仓年化收益率。"
  (if (null accounts) "—"
    (let* ((query (concat "acct:^("
                          (mapconcat
                           (lambda (name)
                             (replace-regexp-in-string "[(){}|]" (lambda (char) (concat "\\" char))
                                                       (regexp-quote name) t t))
                           accounts "|")
                          ")$"))
           (html (loki-ledger--bill-process
                  journal "hledger" "-f" "-" "holdings" "-H" "--real" "-e" end
                  (concat "--value=" date) "-c" "0.00 %" "-O" "html" query)))
      (with-temp-buffer
        (insert html)
        ;; holdings 的 CSV 缺少合计行，HTML 使用独立的合计单元格。
        (let* ((root (libxml-parse-html-region (point-min) (point-max)))
               (cell (car (dom-by-class root "xirr coltotal")))
               (value (and cell (string-trim (dom-texts cell)))))
          (unless cell (error "hledger 持仓结果缺少年化收益率合计"))
          (if (string-blank-p value) "—" (string-replace " " "" value)))))))

(defun loki-ledger--investment-results (queries)
  "使用一次账单展开，为 QUERIES 批量计算成本、市值、已实现收益和费用。"
  (let* ((context (loki-ledger--investment-context))
               (journal (nth 0 context)) (date (nth 1 context))
               (end (nth 2 context)) (year (nth 3 context))
               (default-directory (file-name-as-directory loki-ledger-journal-directory))
               (costs (loki-ledger--investment-balances journal end "-B"))
               (values (loki-ledger--investment-balances journal end (concat "--value=" date ",¥")))
               (transactions (loki-ledger--investment-json journal "print" "--explicit" "--lots"
                                                              "-b" (concat year "-01-01")
                                                              "-e" end loki-ledger--investment-accounts))
               (projects (mapcar (lambda (query)
                                   (list query (loki-ledger--investment-regexp query) 0 0))
                                 queries))
               (case-fold-search t)
               (accounts (delete-dups (append (mapcar #'car costs) (mapcar #'car values)))))
    (dolist (transaction transactions)
      (let* ((postings (loki-ledger--cash-flow-postings transaction))
             (holdings (cl-remove-if-not
                        (lambda (posting)
                          (string-match-p (rx string-start "资产:" (or "债券" "权益" "商品")
                                               (or ":" string-end)) (car posting)))
                        postings))
             (sales (loki-ledger--investment-sales holdings)))
        (dolist (posting holdings)
          (cl-pushnew (car posting) accounts :test #'equal))
        (when sales
          (let ((fees
                 (cl-loop for (account . amounts) in postings
                          when (member account loki-ledger--investment-fees)
                          sum (loki-ledger--investment-yuan amounts account))))
            (dolist (project projects)
              (let* ((regexp (nth 1 project))
                     (matched (cl-remove-if-not
                               (lambda (sale) (string-match-p regexp (car sale))) sales)))
                (dolist (sale matched)
                  (unless (numberp (cdr sale))
                    (user-error "%s 的卖出记录缺少人民币批次成本或成交价（%s）"
                                (car sale) (alist-get 'tdate transaction)))
                  (cl-incf (nth 2 project) (cdr sale)))
                (when (cl-every (lambda (posting) (string-match-p regexp (car posting))) holdings)
                  (cl-incf (nth 3 project) fees))))))))
    (mapcar
     (lambda (project)
       (let* ((regexp (nth 1 project))
              (matched (cl-remove-if-not (lambda (name) (string-match-p regexp name)) accounts))
              (cost (cl-loop for (name . amounts) in costs
                             when (member name matched)
                             sum (loki-ledger--investment-yuan amounts name)))
              (value (cl-loop for (name . amounts) in values
                              when (member name matched)
                              sum (loki-ledger--investment-yuan amounts name))))
         (cons (car project)
               (list :cost cost :value value
                     :holding-rate (if (zerop cost) "—"
                                     (format "%.2f%%" (/ (* 100.0 (- value cost)) cost)))
                     :xirr (loki-ledger--investment-xirr journal end date matched)
                     :realized (nth 2 project) :fees (nth 3 project)))))
     projects)))

(defun loki-ledger-project-profit (query measure)
  "返回 QUERY 匹配项目的 MEASURE，供表格公式读取。"
  (if (string-blank-p query) ""
    (let ((row (assoc query (or loki-ledger--investment-results
                               (loki-ledger--investment-results (list query))))))
      (or (plist-get (cdr row) measure) (error "未知的投资项目列 %s" measure)))))

(defun loki-ledger--investment-recalculate (recalculate &rest args)
  "为当前投资表批量取数，再调用 Org 重算。"
  (let* ((rows (org-table-to-lisp))
         (queries (delete-dups (cl-loop for row in (cddr rows)
                                        for query = (and (consp row) (nth 1 row))
                                        when (and query (not (string-blank-p query)))
                                        collect (substring-no-properties query))))
         (loki-ledger--investment-results (and queries (loki-ledger--investment-results queries))))
    (atomic-change-group (apply recalculate args))))

(provide 'loki-ledger-investment)

;;; loki-ledger-investment.el ends here
