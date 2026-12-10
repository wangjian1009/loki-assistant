;;; loki-ledger-xueqiu.el --- 雪球基金账单导入 -*- lexical-binding: t; -*-

;;; Code:

(require 'json)
(require 'calendar)
(require 'rx)
(require 'loki-ledger-bill)

(defconst loki-ledger--xueqiu-ego-script
  (expand-file-name "loki-ledger-xueqiu-ego.js"
                    (file-name-directory (or load-file-name buffer-file-name)))
  "雪球基金浏览器下载脚本。")

(defconst loki-ledger--xueqiu-order-id
  (rx line-start (* blank) ";" (* blank) "雪球订单" (any ":：") (* blank) (group (+ digit)) word-end))

(defconst loki-ledger--xueqiu-date-pattern
  (rx (= 4 digit) "-" (= 2 digit) "-" (= 2 digit)))

(defconst loki-ledger--xueqiu-lot
  (rx line-start (+ blank) (group "资产:" (+ (not (any " \t\n"))) ":雪球基金:" (+ (not (any " \t\n"))))
      (>= 2 blank) (group (+ (any "0123456789.,"))) (+ blank)
      (group (+? (not (any "\n;{}"))))
      (optional (+ blank) "{" (group (= 4 digit) "-" (= 2 digit) "-" (= 2 digit)) "}")
      (+ blank) "@@" (+ blank) (group (+ (any "0123456789.,"))) (+ blank) "¥"
      (group (* blank) (optional (any "=;") (* nonl))) line-end))

(defcustom loki-ledger-xueqiu-bank-account "资产:现金:招行日常卡3213"
  "现金宝充值对应的 hledger 银行账户。"
  :type 'string)

(defcustom loki-ledger-xueqiu-payment-label "现金宝(招商银行3213)"
  "雪球基金确认明细中的支付方式。"
  :type 'string)

(defun loki-ledger--xueqiu-date-p (date)
  "检查 DATE 是否为有效的 ISO 日期。"
  (when (and (stringp date)
             (string-match-p (concat "\\`" loki-ledger--xueqiu-date-pattern "\\'") date))
    (let ((year (string-to-number (substring date 0 4)))
          (month (string-to-number (substring date 5 7)))
          (day (string-to-number (substring date 8 10))))
      (and (> year 0) (<= 1 month 12)
           (<= 1 day (calendar-last-day-of-month month year))))))

(defun loki-ledger--xueqiu-decimal (value unit)
  "将 VALUE 转为去掉 UNIT 和千分位的十进制文本，保留小数位。"
  (let ((digits (string-replace "," "" (string-remove-suffix unit (string-trim value)))))
    (unless (string-match (rx string-start (group (+ digit)) (optional (group "." (+ digit))) string-end)
                          digits)
      (error "雪球明细中的数值无效：%s" value))
    (concat (number-to-string (string-to-number (match-string 1 digits))) (match-string 2 digits))))

(defun loki-ledger--xueqiu-cents (value)
  "将雪球金额 VALUE 精确转换为整数分。"
  (let* ((parts (string-split (loki-ledger--xueqiu-decimal value "元") "\\."))
         (fraction (concat (cadr parts) "00")))
    (unless (string-match-p (rx string-start (* "0") string-end) (substring fraction 2))
      (error "雪球明细中的金额精度超过分：%s" value))
    (+ (* 100 (string-to-number (car parts))) (string-to-number (substring fraction 0 2)))))

(defun loki-ledger--xueqiu-yuan (cents)
  "将非负整数分 CENTS 写为两位小数的元。"
  (format "%d.%02d" (/ cents 100) (% cents 100)))

(defun loki-ledger--xueqiu-shares-key (shares)
  "将份额 SHARES 的尾部零归一化，供精确比较。"
  (if (string-search "." shares)
      (string-remove-suffix "." (string-trim-right shares "0+"))
    shares))

(defun loki-ledger--xueqiu-fund-name (name)
  "将 NAME 的全角括号归一为半角。"
  (string-replace "）" ")" (string-replace "（" "(" name)))

(defun loki-ledger--xueqiu-scheme (plan)
  "将雪球的 PLAN 名称转为账本中的方案名。"
  (string-replace "方案" ""
                  (replace-regexp-in-string (rx string-start (optional "子") "账户｜") "" plan)))

(defun loki-ledger--xueqiu-fund-account (name scheme)
  "根据基金 NAME 和方案 SCHEME 生成账本账户。"
  (let ((category
         (cond
          ((equal name "摩根海外稳健配置混合(QDII-FOF)人民币A") "债券")
          ((equal name "摩根全球天然资源混合(QDII)C") "商品")
          ((string-search "债" name) "债券")
          ((string-search "黄金" name) "商品")
          (t "权益"))))
    (format "资产:%s:雪球基金:%s" category scheme)))

(defun loki-ledger--xueqiu-recorded-lots (transaction)
  "读取已入账 TRANSACTION 的批次及其在分录内的位置。"
  (save-match-data
    (let ((position 0) lots)
      (while (string-match loki-ledger--xueqiu-lot transaction position)
        (let* ((account (match-string 1 transaction))
               (shares (match-string 2 transaction))
               (name (match-string 3 transaction))
               (cost (match-string 5 transaction))
               (line (cons (1- (match-beginning 0)) (match-end 0)))
               (share-span (cons (match-beginning 2) (match-end 2)))
               (date-span (when (match-beginning 4)
                            (cons (match-beginning 4) (match-end 4))))
               (suffix-start (match-beginning 6))
               (name-end (match-end 3)))
          (setq position (match-end 0))
          (push (list :key (list account (loki-ledger--xueqiu-fund-name (string-trim name "\"" "\""))
                                 (loki-ledger--xueqiu-cents cost))
                      :shares (loki-ledger--xueqiu-decimal shares "份")
                      :line line :share-span share-span :date-span date-span
                      :name-end name-end :suffix-start suffix-start)
                lots)))
      (nreverse lots))))

(defun loki-ledger--xueqiu-index-orders (journal)
  "索引 JOURNAL 中的订单日期，以及有买入金额但份额为零的原分录。"
  (let ((recorded (make-hash-table :test 'equal))
        (incomplete (make-hash-table :test 'equal))
        (transaction-pattern
         (concat "^" loki-ledger--xueqiu-date-pattern
                 (rx (optional (any " \t=*") (* nonl)) "\n"
                     (* (+ blank) (not (any " \t\n")) (* nonl) (optional "\n"))))))
    (with-temp-buffer
      (insert journal)
      (goto-char (point-min))
      (while (re-search-forward transaction-pattern nil t)
        (let ((transaction (string-trim-right (match-string-no-properties 0) "\n+")))
          (when (string-match loki-ledger--xueqiu-order-id transaction)
            (let* ((id (match-string 1 transaction))
                   (has-unconfirmed-lot
                    (cl-some (lambda (lot)
                               (and (> (nth 2 (plist-get lot :key)) 0)
                                    (equal "0" (loki-ledger--xueqiu-shares-key (plist-get lot :shares)))))
                             (loki-ledger--xueqiu-recorded-lots transaction))))
              (when (and (gethash id recorded)
                         (or (gethash id incomplete) has-unconfirmed-lot))
                (error "订单 %s 有多处待确认分录" id))
              (puthash id (substring transaction 0 10) recorded)
              (when has-unconfirmed-lot
                (puthash id transaction incomplete)))))))
    (cons recorded incomplete)))

(defun loki-ledger--xueqiu-confirmed-lots (order scheme)
  "按账户、商品和金额归集 ORDER 在 SCHEME 下已确认的批次。"
  (let (lots)
    (dolist (trade (alist-get 'trades order))
      (let* ((name (loki-ledger--xueqiu-fund-name (alist-get 'name trade)))
             (shares (loki-ledger--xueqiu-decimal (alist-get 'shares trade) "份"))
             (day (alist-get 'date trade))
             (cost (loki-ledger--xueqiu-cents (alist-get 'amount trade)))
             (key (list (loki-ledger--xueqiu-fund-account name scheme) name cost))
             (group (assoc key lots)))
        (unless (and (not (string-empty-p name))
                     (string-match-p (rx string-start (= 6 digit) string-end) (alist-get 'code trade))
                     (not (equal "0" (loki-ledger--xueqiu-shares-key shares)))
                     (> cost 0) (loki-ledger--xueqiu-date-p day))
          (error "雪球订单 %s 的基金确认明细无效" (alist-get 'id order)))
        (if group
            (setcdr group (cons (cons shares day) (cdr group)))
          (push (list key (cons shares day)) lots))))
    (dolist (group lots)
      (setcdr group (nreverse (cdr group))))
    (nreverse lots)))

(defun loki-ledger--xueqiu-complete-order (previous order scheme)
  "用 ORDER 补齐 PREVIOUS 内的零份额，保留原有扣款和余额断言。"
  (let* ((lots (loki-ledger--xueqiu-confirmed-lots order scheme))
         (recorded (loki-ledger--xueqiu-recorded-lots previous))
         (total (loki-ledger--xueqiu-cents (alist-get 'amount order)))
         (id (alist-get 'id order))
         edits)
    (unless (= total
               (cl-loop for lot in recorded sum (nth 2 (plist-get lot :key)))
               (cl-loop for (key . values) in lots sum (* (nth 2 key) (length values))))
      (error "雪球订单 %s 已入账金额与确认金额不符" id))
    ;; 先匹配已入账的正份额，再将剩下的确认数据分配给零份额。
    (dolist (lot (cl-stable-sort recorded
                                 (lambda (left right)
                                   (and (not (equal left "0")) (equal right "0")))
                                 :key (lambda (lot)
                                        (loki-ledger--xueqiu-shares-key (plist-get lot :shares)))))
      (let* ((shares (loki-ledger--xueqiu-shares-key (plist-get lot :shares)))
             (key (plist-get lot :key))
             (group (assoc key lots)))
        (cond
         ((not (equal shares "0"))
          (let ((match (cl-find shares (cdr group) :test #'equal
                                :key (lambda (value) (loki-ledger--xueqiu-shares-key (car value))))))
            (unless match (error "雪球订单 %s 无法核对已有基金份额" id))
            (setcdr group (delq match (cdr group)))))
         ((= (length (cdr group)) 1)
          (let ((confirmed (cadr group))
                (date-span (plist-get lot :date-span))
                (name-end (plist-get lot :name-end)))
            (push (cons (plist-get lot :share-span) (car confirmed)) edits)
            (cond
             (date-span (push (cons date-span (cdr confirmed)) edits))
             ((not (equal (substring previous 0 10) (cdr confirmed)))
              (push (cons (cons name-end name-end) (format " {%s}" (cdr confirmed))) edits)))
            (setcdr group nil)))
         ((and (null (cdr group)) (= (nth 2 key) 0))
          (push (cons (plist-get lot :line) "") edits))
         (t (error "雪球订单 %s 无法唯一核对已有基金份额" id)))))
    (when (cl-some #'cdr lots)
      (error "雪球订单 %s 已有分录缺少对应的确认明细" id))
    (dolist (edit (sort edits (lambda (left right) (> (caar left) (caar right)))))
      (setq previous (concat (substring previous 0 (caar edit)) (cdr edit)
                             (substring previous (cdar edit)))))
    previous))

(defconst loki-ledger--xueqiu-cashbox "资产:现金:雪球基金:现金宝")

(defun loki-ledger--xueqiu-recharge-postings (journal day total id)
  "核对 JOURNAL 中 DAY、金额 TOTAL 对应的现金宝编号 ID，生成充值分录。"
  (unless (string-match-p (concat (rx line-start (* blank) ";" (* blank) "雪球现金宝" (any ":：") (* blank))
                                 (regexp-quote id) (rx word-end))
                          journal)
    (let ((start 0)
          (prefix (concat "^" day (rx (* nonl) "\n"
                                      (* (+ blank) (not (any " \t\n")) (* nonl) (optional "\n")))))
          (debit (concat (rx line-start (+ blank))
                         (regexp-quote loki-ledger-xueqiu-bank-account)
                         (rx (+ blank) "-" (group (+ (any "0123456789.,"))) (+ blank) "¥"))))
      (while (string-match prefix journal start)
        (let ((transaction (match-string 0 journal))
              (debit-start 0))
          (setq start (match-end 0))
          (when (or (string-search loki-ledger--xueqiu-cashbox transaction)
                    (catch 'matching-debit
                      (while (string-match debit transaction debit-start)
                        (setq debit-start (match-end 0))
                        (when (= total (loki-ledger--xueqiu-cents (match-string 1 transaction)))
                          (throw 'matching-debit t)))))
            (error "%s 已有可能对应的现金宝或银行分录，请核对充值 %s" day id)))))
    (let ((amount (loki-ledger--xueqiu-yuan total)))
      (list (concat "    ; 雪球现金宝: " id)
            (format "    %s  -%s ¥" loki-ledger-xueqiu-bank-account amount)
            (format "    %s  %s ¥" loki-ledger--xueqiu-cashbox amount)))))

(defun loki-ledger--xueqiu-new-order (order scheme cash journal)
  "核对 ORDER 的 CASH 流水并生成 SCHEME 的新分录。"
  (let* ((day (alist-get 'date order))
         (id (alist-get 'id order))
         (trades (alist-get 'trades order))
         (costs (mapcar (lambda (trade) (loki-ledger--xueqiu-cents (alist-get 'amount trade))) trades))
         (total (apply #'+ costs))
         (card (and (string-match (rx (group (= 4 digit)) (any ")）") string-end)
                                  loki-ledger-xueqiu-payment-label)
                    (match-string 1 loki-ledger-xueqiu-payment-label)))
         (payments (cl-loop for row in cash
                            when (and (equal "现金宝买入基金" (alist-get 'action row))
                                      (equal card (alist-get 'last4 row)))
                            collect (loki-ledger--xueqiu-cents (alist-get 'amount row))))
         (recharges (cl-remove-if-not (lambda (row) (equal "现金宝充值" (alist-get 'action row))) cash))
         (recharge (car recharges)))
    (unless (and card (string-suffix-p card loki-ledger-xueqiu-bank-account)
                 (cl-every (lambda (trade)
                             (equal loki-ledger-xueqiu-payment-label (alist-get 'payment trade)))
                           trades))
      (error "%s 雪球订单 %s 的支付账户与配置不符" day id))
    (unless (and trades (equal (sort costs #'<) (sort payments #'<))
                 (= total (loki-ledger--xueqiu-cents (alist-get 'amount order))))
      (error "%s 雪球订单 %s 的子基金确认金额与现金宝扣款不一致" day id))
    (unless (and (= (length recharges) 1)
                 (= total (loki-ledger--xueqiu-cents (alist-get 'amount recharge)))
                 (equal card (alist-get 'last4 recharge))
                 (string-match-p (rx string-start (+ digit) string-end) (alist-get 'id recharge)))
      (error "%s 雪球订单 %s 无法唯一核对同日现金宝充值" day id))
    (string-join
     (append (list (format "%s 雪球基金-%s-%s" day scheme (alist-get 'action order))
                   (concat "    ; 雪球订单: " id))
             (loki-ledger--xueqiu-recharge-postings journal day total (alist-get 'id recharge))
             (list (format "    %s  -%s ¥" loki-ledger--xueqiu-cashbox (loki-ledger--xueqiu-yuan total)))
             (cl-loop for ((account name cost) . values) in (loki-ledger--xueqiu-confirmed-lots order scheme)
                      for commodity = (decode-coding-string (json-serialize name) 'utf-8)
                      append (cl-loop for (shares . lot-day) in values
                                      collect (format "    %s  %s %s {%s} @@ %s ¥"
                                                      account shares commodity lot-day
                                                      (loki-ledger--xueqiu-yuan cost)))))
     "\n")))

(defun loki-ledger--xueqiu-build-entries (data journal index)
  "将 Ego 返回的 DATA 转换为可放置到 JOURNAL 的分录。INDEX 是已有订单索引。"
  (let ((recorded (car index))
        (incomplete (cdr index))
        (seen (make-hash-table :test 'equal))
        (days (make-hash-table :test 'equal))
        (orders (cl-stable-sort (copy-sequence (alist-get 'orders data)) #'string<
                                :key (lambda (order)
                                       (concat (alist-get 'date order) (alist-get 'id order)))))
        entries)
    (dolist (order orders)
      (let* ((day (alist-get 'date order))
             (id (alist-get 'id order))
             (previous (gethash id incomplete))
             (scheme (loki-ledger--xueqiu-scheme (alist-get 'plan order))))
        (unless (and (loki-ledger--xueqiu-date-p day)
                     (string-match-p (rx string-start (+ digit) string-end) id)
                     (string-match-p (rx string-start (+ (or word "_" "-")) string-end) scheme)
                     (member (alist-get 'action order) '("定投" "买入")))
          (error "%s 雪球订单 %s 的交易信息无效" day id))
        (when (gethash id seen)
          (error "Ego 返回了重复的雪球订单 %s" id))
        (puthash id t seen)
        (cond
         (previous
          (push (list (cons 'date (substring previous 0 10)) (cons 'id id) (cons 'previous previous)
                      (cons 'text (loki-ledger--xueqiu-complete-order previous order scheme)))
                entries))
         ((not (gethash id recorded))
          (when (gethash day days)
            (error "%s 有多笔待导入订单，无法唯一匹配现金宝扣款" day))
          (puthash day t days)
          (let ((cash (cl-remove-if-not (lambda (row) (equal day (alist-get 'date row)))
                                       (alist-get 'cash data))))
            (push (list (cons 'date day) (cons 'id id)
                        (cons 'text (loki-ledger--xueqiu-new-order order scheme cash journal)))
                  entries))))))
    (nreverse entries)))

(defun loki-ledger--xueqiu-holding-assertions (holding)
  "把雪球的 HOLDING 转为各基金的份额断言数据。"
  (let* ((plan (alist-get 'plan holding))
         (scheme (loki-ledger--xueqiu-scheme plan))
         (funds (alist-get 'funds holding))
         (seen (make-hash-table :test 'equal)))
    (unless funds
      (error "雪球基金 %s 缺少可核对的持仓快照" plan))
    (cl-loop for fund in funds
             for name = (loki-ledger--xueqiu-fund-name (alist-get 'name fund))
             for shares = (loki-ledger--xueqiu-decimal (alist-get 'shares fund) "份")
             for commodity = (decode-coding-string (json-serialize name) 'utf-8)
             for account = (loki-ledger--xueqiu-fund-account name scheme)
             do (when (or (string-empty-p name) (gethash name seen))
                  (error "雪球基金 %s 的持仓明细无效：%s" plan name))
             do (puthash name t seen)
             collect (list (list account name) commodity (format "= %s %s" shares commodity)))))

(defun loki-ledger--xueqiu-merge-holdings (transaction holdings)
  "把 HOLDINGS 的份额断言写入 TRANSACTION 的对应成交行。"
  (let* ((assertions (mapcan #'loki-ledger--xueqiu-holding-assertions holdings))
         (lots (make-hash-table :test 'equal))
         edits
         extra-postings)
    ;; 同一基金分批成交时，在最后一行检查累计份额。
    (dolist (lot (loki-ledger--xueqiu-recorded-lots transaction))
      (puthash (take 2 (plist-get lot :key)) lot lots))
    (cl-loop for (key commodity assertion) in assertions
             for lot = (gethash key lots)
             when lot
             do (let* ((start (plist-get lot :suffix-start))
                       (end (cdr (plist-get lot :line)))
                       (suffix (string-trim-left (substring transaction start end))))
                  (if (string-prefix-p "=" suffix)
                      ;; 保留成交行已有的断言，在同笔交易内检查最新份额。
                      (push (format "    %s  0 %s %s" (car key) commodity assertion)
                            extra-postings)
                    (push (cons start assertion) edits))))
    (with-temp-buffer
      (insert transaction)
      (dolist (edit (sort edits (lambda (left right) (> (car left) (car right)))))
        (goto-char (1+ (car edit)))
        (insert " " (cdr edit)))
      (goto-char (point-max))
      (dolist (posting (nreverse extra-postings))
        (insert "\n" posting))
      (buffer-string))))

(defun loki-ledger--xueqiu-assert-last-entry (entries data journal)
  "在 ENTRIES 的最后一笔加入 DATA 提供的持仓断言。
同日补齐的旧分录按 JOURNAL 中的原位排序，当天新分录排在旧分录后。"
  (when entries
    (let* ((holdings (alist-get 'holdings data))
           (orders (alist-get 'orders data))
           (plans (mapcar (lambda (entry)
                            (let ((order (cl-find (alist-get 'id entry) orders :test #'equal
                                                  :key (lambda (row) (alist-get 'id row)))))
                              (loki-ledger--xueqiu-scheme (alist-get 'plan order))))
                          entries))
           (available (mapcar (lambda (holding)
                                (loki-ledger--xueqiu-scheme (alist-get 'plan holding)))
                              holdings))
           (last-date (car (sort (mapcar (lambda (entry) (alist-get 'date entry)) entries) #'string>)))
           (last-position -1)
           last-entry)
      (unless (and (cl-every (lambda (plan) (member plan available)) plans)
                   (= (length available) (length (delete-dups (copy-sequence available)))))
        (error "雪球基金导入缺少对应方案的持仓快照"))
      (dolist (entry entries)
        (when (equal last-date (alist-get 'date entry))
          (let* ((previous (alist-get 'previous entry))
                 (position (if previous
                               (or (string-search previous journal)
                                   (error "找不到待补齐的雪球订单"))
                             (length journal))))
            (when (>= position last-position)
              (setq last-position position last-entry entry)))))
      (setf (alist-get 'text last-entry)
            (loki-ledger--xueqiu-merge-holdings (alist-get 'text last-entry) holdings))))
  entries)

(defun loki-ledger-xueqiu-start-date (journal year)
  "从 JOURNAL 中最近的雪球订单日回溯到 YEAR 最早的待补齐订单。"
  (let* ((index (loki-ledger--xueqiu-index-orders journal))
         (prefix (concat year "-"))
         (start (concat prefix "01-01")))
    (maphash (lambda (_id date)
               (when (and (string-prefix-p prefix date) (string< start date))
                 (setq start date)))
             (car index))
    (maphash (lambda (_id transaction)
               (let ((date (substring transaction 0 10)))
                 (when (and (string-prefix-p prefix date) (string< date start))
                   (setq start date))))
             (cdr index))
    start))

(defun loki-ledger--xueqiu-download (start end index)
  "通过 Ego 查询 START 至 END 之前的订单，用 INDEX 跳过已完整入账的订单。"
  (let* ((script (with-temp-buffer
                   (insert-file-contents loki-ledger--xueqiu-ego-script)
                   (buffer-string)))
         (options (json-serialize
                   (list (cons 'start start) (cons 'end end)
                         (cons 'recorded (vconcat (sort (hash-table-keys (car index)) #'string<)))
                         (cons 'refresh (vconcat (sort (hash-table-keys (cdr index)) #'string<))))))
         (source (concat "void (async () => {\nconst options = " options ";\n" script "\n})()\n"))
         (output (with-timeout (180 (error "Ego 雪球下载超时"))
                   (loki-ledger--bill-process source "ego-browser" "nodejs"))))
    (when (string-match "^XUEQIU_ERROR \\(.+\\)$" output)
      (error "Ego 雪球下载失败：%s" (match-string 1 output)))
    (unless (string-match "^XUEQIU_JSON \\(.+\\)$" output)
      (error "Ego 未返回雪球交易数据"))
    (let ((data (json-parse-string (match-string 1 output)
                                   :object-type 'alist :array-type 'list :null-object nil)))
      (unless (and (assq 'orders data) (assq 'cash data)
                   (assq 'pending_dates data) (assq 'holdings data))
        (error "Ego 返回的雪球交易数据缺少必要字段"))
      data)))

(defun loki-ledger-xueqiu-generate-entries (journal start end)
  "从 START 到 END 之前查询雪球基金并根据 JOURNAL 生成分录。"
  (unless (and (loki-ledger--xueqiu-date-p start) (loki-ledger--xueqiu-date-p end)
               (string< start end))
    (error "雪球导入的起止日期无效"))
  (let* ((index (loki-ledger--xueqiu-index-orders journal))
         (data (loki-ledger--xueqiu-download start end index)))
    (list (cons 'entries (loki-ledger--xueqiu-assert-last-entry
                          (loki-ledger--xueqiu-build-entries data journal index) data journal))
          (cons 'pending_dates (alist-get 'pending_dates data)))))

;;;###autoload
(defun loki-ledger-import-xueqiu (&optional from)
  "下载雪球基金订单，插入新订单并补齐已确认的在途订单。
FROM 指定起始日。交互时输入前缀参数可修改起始日。"
  (interactive "P")
  (let ((year (loki-ledger--bill-year)))
    (unless year
      (user-error "请在年度 Org 账单缓冲区运行雪球基金导入"))
    (unless (verify-visited-file-modtime (current-buffer))
      (user-error "账单文件已在磁盘上变更，请先重新读取"))
    (save-restriction
      (widen)
      (let* ((tick (buffer-chars-modified-tick))
             (journal (loki-ledger--bill-journal year))
             (default-start (loki-ledger-xueqiu-start-date journal year))
             (start (cond ((stringp from) from)
                          (from (read-string "雪球基金导入起始日（YYYY-MM-DD） " default-start))
                          (t default-start)))
             (end (format "%04d-01-01" (1+ (string-to-number year)))))
        (unless (string-match-p (concat "\\`" year "-[0-9]\\{2\\}-[0-9]\\{2\\}\\'") start)
          (user-error "导入起始日必须在 %s 年内" year))
        (message "正在下载 %s 起的雪球基金订单…" start)
        (let* ((data (loki-ledger-xueqiu-generate-entries journal start end))
               (entries (alist-get 'entries data))
               (pending-dates (alist-get 'pending_dates data))
               (updated (cl-count-if (lambda (entry) (alist-get 'previous entry)) entries)))
          (unless (and (= tick (buffer-chars-modified-tick))
                       (verify-visited-file-modtime (current-buffer)))
            (user-error "下载期间账单已变更，请重新运行导入"))
          (loki-ledger-place-entries entries year)
          (message "雪球基金新增 %d 笔，补齐 %d 笔，查询范围内待确认 %d 笔"
                   (- (length entries) updated) updated (length pending-dates))
          (length entries))))))

(provide 'loki-ledger-xueqiu)

;;; loki-ledger-xueqiu.el ends here
