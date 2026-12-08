;;; loki-ledger-cash-flow.el --- 投资现金流明细 -*- lexical-binding: t; -*-

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'subr-x)
(require 'loki-ledger)

(defun loki-ledger--cash-flow-postings (transaction)
  "取 TRANSACTION 的真实分录，将含批次的账户还原为账本账户名。"
  (cl-loop for posting in (alist-get 'tpostings transaction)
           when (equal (alist-get 'preal posting) "RealPosting")
           collect (cons (car (split-string (alist-get 'paccount posting) ":{"))
                         (alist-get 'pamount posting))))

(defun loki-ledger--cash-flow-quantity (amount)
  "读取 hledger JSON 中 AMOUNT 的数值。"
  (alist-get 'floatingPoint (alist-get 'aquantity amount)))

(defun loki-ledger--cash-flow-amount (amount commodity)
  "将 AMOUNT 按成交价折算为 COMMODITY，返回带符号的金额。"
  (let* ((quantity (loki-ledger--cash-flow-quantity amount))
         (cost (alist-get 'acost amount))
         (price (alist-get 'contents cost)))
    (cond
     ((equal (alist-get 'acommodity amount) commodity) quantity)
     ((equal (alist-get 'acommodity price) commodity)
      (let ((value (abs (loki-ledger--cash-flow-quantity price))))
        (if (equal (alist-get 'tag cost) "TotalCost")
            (if (< quantity 0) (- value) value)
          (* quantity value))))
     (t 0))))

(defun loki-ledger--cash-flow-project (account)
  "从 ACCOUNT 提取证券、基金和购置项目，并标记计算方式。"
  (pcase (split-string account ":")
    (`("资产" ,(or "权益" "债券" "商品") ,project . ,rest)
     (cons 'security (if (and (equal project "华为") rest)
                         (concat project " " (car rest))
                       project)))
    ((or `(,(or "资产" "支出") ,(or "不动" "不动产") ,project . ,_)
         `(,(or "不动" "不动产") ,project . ,_))
     (cons 'purchase project))
    ((or `(,(or "资产" "支出") "物品" ,project . ,rest)
         `("物品" ,project . ,rest))
     (cons 'purchase (if (and (equal project "汽车") rest) (car rest) project)))))

(defun loki-ledger--cash-flow-income-project (account)
  "从 ACCOUNT 提取利息、分红或租金项目。"
  (pcase (split-string account ":")
    (`("收入" "被动" "利息" . ,rest) (or (car rest) "利息"))
    (`("收入" "被动" ,(or "权益" "债券" "商品") "分红" . ,rest)
     (or (car rest) "分红"))
    (`("收入" "被动" "分红" . ,rest) (or (car rest) "分红"))
    (`("收入" "被动" ,(or "不动" "不动产") "租金" . ,rest)
     (or (car rest) "租金"))))

(defun loki-ledger--cash-flow-add (table key amount)
  "把 AMOUNT 加到 TABLE 的 KEY 对应合计。"
  (puthash key (+ amount (gethash key table 0)) table))

(defun loki-ledger--cash-flow-allocate (cents weights)
  "按 WEIGHTS 的项目金额分摊 CENTS，保证分摊后的分数之和等于 CENTS。"
  (let ((remaining cents)
        (weight-left (float (apply #'+ (hash-table-values weights)))))
    (cl-loop for (project . rest) on (sort (hash-table-keys weights) #'string<)
             for weight = (gethash project weights)
             for amount = (if rest (round (* remaining (/ weight weight-left))) remaining)
             do (cl-decf remaining amount)
                (cl-decf weight-left weight)
             collect (cons project amount))))

(defun loki-ledger--cash-flow-paid (cents amounts)
  "在现金变动 CENTS 内，取 AMOUNTS 中同向的已收付款并按项目分摊。"
  (let ((weights (make-hash-table :test #'equal)))
    (maphash (lambda (project amount)
               (when (> (* amount cents) 0)
                 (puthash project (abs amount) weights)))
             amounts)
    (let ((total (round (* 100 (apply #'+ (hash-table-values weights))))))
      (loki-ledger--cash-flow-allocate
       (if (< cents 0) (- (min (- cents) total)) (min cents total)) weights))))

(defun loki-ledger--cash-flow-transaction (transaction commodity totals)
  "把 TRANSACTION 中 COMMODITY 的投资现金流计入 TOTALS。"
  (let* ((postings (loki-ledger--cash-flow-postings transaction))
         (cash (cl-loop for (account . amounts) in postings
                        when (string-match-p "\\`资产:\\(?:现金\\|资金\\)\\(?::\\|\\'\\)" account)
                        sum (cl-loop for amount in amounts
                                     when (equal (alist-get 'acommodity amount) commodity)
                                     sum (loki-ledger--cash-flow-quantity amount))))
         (buys (make-hash-table :test #'equal))
         (sales (make-hash-table :test #'equal))
         (bases (make-hash-table :test #'equal))
         (unpriced-sales nil)
         (purchases (make-hash-table :test #'equal))
         (income (make-hash-table :test #'equal)))
    (unless (or (zerop (round (* cash 100)))
                (and (string-suffix-p "-01-01" (alist-get 'tdate transaction))
                     (member (alist-get 'tdescription transaction) '("开户" "期初余额"))))
      (pcase-dolist (`(,account . ,amounts) postings)
        (pcase (loki-ledger--cash-flow-project account)
          (`(security . ,project)
           (dolist (amount amounts)
             (let ((value (loki-ledger--cash-flow-amount amount commodity)))
               (cond
                ((> value 0) (loki-ledger--cash-flow-add buys project value))
                ((< value 0)
                 (loki-ledger--cash-flow-add sales project (- value))
                 (let ((basis (alist-get 'cbCost (alist-get 'acostbasis amount))))
                   (if (equal (alist-get 'acommodity basis) commodity)
                       (loki-ledger--cash-flow-add
                        bases project (* (abs (loki-ledger--cash-flow-quantity amount))
                                         (loki-ledger--cash-flow-quantity basis)))
                     (push project unpriced-sales))))))))
          (`(purchase . ,project)
           (dolist (amount amounts)
             (loki-ledger--cash-flow-add purchases project
                                        (loki-ledger--cash-flow-amount amount commodity))))
          (_
           (when-let* ((project (loki-ledger--cash-flow-income-project account)))
             (dolist (amount amounts)
               (when (equal (alist-get 'acommodity amount) commodity)
                 (loki-ledger--cash-flow-add income project
                                            (- (loki-ledger--cash-flow-quantity amount)))))))))
      (let ((investment-cash (round (* cash 100))))
        ;; 购置类只计已付现金。同笔支付中的其他费用保持原有归类。
        (pcase-dolist (`(,project . ,cents)
                       (loki-ledger--cash-flow-paid (- investment-cash) purchases))
          (loki-ledger--cash-flow-add totals (list "新增投资" project) cents)
          (cl-incf investment-cash cents))
        (cond
         ((and (< investment-cash 0) (> (hash-table-count buys) 0))
          (pcase-dolist (`(,project . ,cents)
                         (loki-ledger--cash-flow-allocate (- investment-cash) buys))
            (loki-ledger--cash-flow-add totals (list "新增投资" project) cents)))
         ((and (> investment-cash 0) (> (hash-table-count sales) 0))
          (when unpriced-sales
            (error "%s 的卖出分录缺少 %s 批次成本：%s"
                   (alist-get 'tdate transaction) commodity
                   (string-join (delete-dups unpriced-sales) "、")))
          ;; 净卖出款由重新投入的买入款和回到现金账户的净额构成。
          (let* ((net-sales (+ (* 100 (apply #'+ (hash-table-values buys)))
                               investment-cash))
                 (cash-share (/ investment-cash (float net-sales))))
            (pcase-dolist (`(,project . ,proceeds)
                           (loki-ledger--cash-flow-allocate investment-cash sales))
              (let ((principal (round (* 100 (gethash project bases) cash-share))))
                (loki-ledger--cash-flow-add totals (list "投资赎回" project) principal)
                (loki-ledger--cash-flow-add totals (list "资本利得" project)
                                           (- proceeds principal))))))
         ((and (zerop (hash-table-count buys)) (zerop (hash-table-count sales)))
          ;; 同笔定投中直接再投资的收益没有单独到账。
          (pcase-dolist (`(,project . ,cents)
                         (loki-ledger--cash-flow-paid investment-cash income))
            (loki-ledger--cash-flow-add totals (list "投资收益" project) cents))))))))

;;;###autoload
(cl-defun loki-ledger-investment-cash-flow (year &key (commodity "¥") journal-dir)
  "返回 YEAR 年投资现金流明细，格式为可直接写入 Org 的四列表格。
COMMODITY 默认为人民币。JOURNAL-DIR 可覆盖年度账本目录。"
  (let* ((period (format "%s" year))
         (journal (expand-file-name (concat period ".ledger")
                                    (or journal-dir loki-ledger-journal-directory)))
         (totals (make-hash-table :test #'equal))
         (categories '("新增投资" "投资赎回" "资本利得" "投资收益")))
    (with-temp-buffer
      (let* ((coding-system-for-read 'utf-8-unix)
             (coding-system-for-write 'utf-8-unix)
             (status (call-process "hledger" nil t nil "-f" journal "print"
                                   "--explicit" "--lots" "-O" "json"
                                   (concat "date:" period))))
        (unless (eq status 0)
          (error "hledger 执行失败（%s）：%s" status (string-trim (buffer-string))))
        (goto-char (point-min))
        (dolist (transaction (json-parse-buffer :object-type 'alist
                                                :array-type 'list :null-object nil))
          (loki-ledger--cash-flow-transaction transaction commodity totals))))
    (let ((keys (sort (hash-table-keys totals)
                      (lambda (a b)
                        (if (equal (car a) (car b))
                            (string< (cadr a) (cadr b))
                          (< (cl-position (car a) categories :test #'equal)
                             (cl-position (car b) categories :test #'equal)))))))
      (cons '("分类" "项目" "金额" "来源")
            (cons 'hline
                  (cl-loop for key in keys
                           for cents = (gethash key totals)
                           unless (zerop cents)
                           collect (append key (list (format "%.2f" (/ cents 100.0))
                                                    "账本分录"))))))))

(provide 'loki-ledger-cash-flow)

;;; loki-ledger-cash-flow.el ends here
