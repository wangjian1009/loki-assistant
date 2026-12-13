;;; loki-ledger-tests.el --- loki-ledger 的测试 -*- lexical-binding: t; -*-

;;; Code:

(require 'ert)
(require 'loki-ledger)
(require 'loki-ledger-xueqiu)

(ert-deftest loki-ledger-test-bill-mode ()
  "账单菜单快捷键随局部模式启用和停用。"
  (with-temp-buffer
    (let ((key (kbd "C-c x")))
      (loki-ledger-mode 1)
      (should (eq (key-binding key) 'loki-ledger-menu))
      (loki-ledger-mode -1)
      (should-not (eq (key-binding key) 'loki-ledger-menu)))))

(ert-deftest loki-ledger-test-menu ()
  "菜单调度账单导入、雪球导入、更新价格、分类和退出。"
  (let (called)
    (cl-letf (((symbol-function 'loki-ledger-import-bill)
               (lambda () (interactive) (push 'bill called)))
              ((symbol-function 'loki-ledger-import-xueqiu)
               (lambda (prefix)
                 (interactive "P")
                 (push prefix called)))
              ((symbol-function 'loki-ledger-update-pricedb)
               (lambda () (interactive) (push 'prices called)))
              ((symbol-function 'loki-ledger-classify-start)
               (lambda () (interactive) (push 'classify called))))
      (let ((unread-command-events (list ?i)))
        (loki-ledger-menu))
      (let ((unread-command-events (list ?x)))
        (loki-ledger-menu '(4)))
      (let ((unread-command-events (list ?p)))
        (loki-ledger-menu))
      (let ((unread-command-events (list ?c)))
        (loki-ledger-menu))
      (let ((unread-command-events (list ?q)))
        (loki-ledger-menu))
      (should (equal called '(classify prices (4) bill))))))

(ert-deftest loki-ledger-test-classify-postings ()
  "分类自动打开 Consult，按频次和最近使用排序，并保留分录格式。"
  (require 'loki-ledger-classify)
  (require 'consult)
  (with-temp-buffer
    (delay-mode-hooks (org-mode))
    (let ((buffer-file-name (expand-file-name "2026-账单.org" temporary-file-directory)))
      (insert "* 账单\n#+name: January\n#+begin_src hledger\n"
              "  2026-01-01 买入\n      支出:unknown          10.00 ¥ ; 备注\n"
              "  2026-01-02 退款\n      * 支出:return         -3.00 ¥\n"
              "  2026-01-03 旧记录\n      支出:饮食:三餐        5.00 ¥\n"
              "      支出:通勤             3.00 ¥\n"
              "      支出:通勤             4.00 ¥\n"
              "      支出:unknown:明细     2.00 ¥\n#+end_src\n"
              "* 报表\n#+begin_example\n    支出:unknown\n    支出:报表账户\n#+end_example\n")
      (goto-char (point-min))
      (org-fold-subtree t)
      (let ((steps '(next previous apply apply))
            (amount-column nil))
        (cl-letf (((symbol-function 'consult--read)
                   (lambda (accounts &rest options)
                     (should-not (plist-get options :sort))
                     (should-not (member "支出:unknown" accounts))
                     (should-not (member "支出:报表账户" accounts))
                     (should-not (org-invisible-p))
                     (pcase (pop steps)
                       ('next
                        (should (looking-at-p "支出:unknown"))
                        (should (equal (car accounts) "支出:通勤"))
                        (setq amount-column (save-excursion (search-forward "10.00") (current-column)))
                        (call-interactively (lookup-key (plist-get options :keymap) (kbd "M-n"))))
                       ('previous
                        (should (looking-at-p "支出:return"))
                        (call-interactively (lookup-key (plist-get options :keymap) (kbd "M-p"))))
                       ('apply
                        (if steps
                            (should (looking-at-p "支出:unknown"))
                          (should (looking-at-p "支出:return"))
                          (should (equal (car accounts) "支出:饮食:三餐"))
                          (should (= amount-column (save-excursion (search-backward "10.00")
                                                                   (forward-char 5)
                                                                   (current-column)))))
                        "支出:饮食:三餐")))))
          (loki-ledger-classify-start))
        (should-not steps))
      (should-not loki-ledger-classify-mode)
      (should (string-match-p "支出:饮食:三餐 +10\\.00 ¥ ; 备注" (buffer-string)))
      (should (string-match-p "\\* 支出:饮食:三餐 +\\(-3\\.00 ¥\\)" (buffer-string)))
      (should (string-search "\n    支出:unknown\n" (buffer-string))))))

(ert-deftest loki-ledger-test-classify-rebuild-on-start ()
  "重新启动时按账单现状重建待分类分录和候选顺序。"
  (require 'loki-ledger-classify)
  (require 'consult)
  (with-temp-buffer
    (delay-mode-hooks (org-mode))
    (let ((buffer-file-name (expand-file-name "2026-账单.org" temporary-file-directory)))
      (insert "#+name: January\n#+begin_src hledger\n"
              "  2026-01-01 待分类\n      支出:unknown  10 ¥\n"
              "  2026-01-02 待确认退款\n      支出:return  -10 ¥\n"
              "  2026-01-03 已分类\n      支出:通勤  5 ¥\n"
              "      支出:通勤  6 ¥\n      支出:通勤  7 ¥\n"
              "      来往:代付  8 ¥\n      来往  9 ¥\n      来往款  4 ¥\n#+end_src\n")
      (goto-char (point-min))
      (cl-letf (((symbol-function 'consult--read)
                 (lambda (accounts &rest options)
                   (let ((prompt (plist-get options :prompt)))
                     (if (looking-at-p "支出:unknown")
                         (progn
                           (should (string-search "剩 2 条" prompt))
                           (should (equal (car accounts) "支出:通勤"))
                           (should (equal (cdr accounts) '("来往" "来往:代付")))
                           "来往:代付")
                       (should (looking-at-p "支出:return"))
                       (should (string-search "剩 1 条" prompt))
                       (should (equal (car accounts) "来往:代付"))
                       (signal 'quit nil))))))
        (loki-ledger-classify-start))
      (goto-char (point-min))
      (should (re-search-forward "来往:代付 +10 ¥" nil t))
      (search-forward "#+end_src")
      (beginning-of-line)
      (insert "  2026-01-04 新增\n      支出:unknown  12 ¥\n")
      (goto-char (point-min))
      (let ((expected '("支出:return" "支出:unknown")))
        (cl-letf (((symbol-function 'consult--read)
                   (lambda (accounts &rest options)
                     (should (looking-at-p (pop expected)))
                     (should (string-search "剩 2 条" (plist-get options :prompt)))
                     (should (equal (car accounts) "支出:通勤"))
                     (if expected
                         (call-interactively (lookup-key (plist-get options :keymap) (kbd "M-n")))
                       (signal 'quit nil)))))
          (loki-ledger-classify-start))
        (should-not expected)))))

(ert-deftest loki-ledger-test-classify-matching-context-first ()
  "标题或备注相同的分类优先，同一笔交易的其他分录不参与推荐。"
  (require 'loki-ledger-classify)
  (with-temp-buffer
    (delay-mode-hooks (org-mode))
    (insert "#+name: January\n#+begin_src hledger\n"
            "  2026-01-01 家常菜\n      支出:餐饮  10 ¥\n"
            "  2026-01-02 停车 ; 广场停车场\n      支出:停车  10 ¥\n"
            "  2026-01-03 付款\n      支出:维修  10 ¥ ; 换锁\n"
            "  2026-01-04 交通\n      支出:通勤  10 ¥\n      支出:通勤  10 ¥\n"
            "  2026-01-05=2026-01-06 * 家常菜\n      支出:衣服  10 ¥\n      支出:unknown\n"
            "  2026-01-07 停车缴费\n      ; 广场停车场\n      支出:unknown\n"
            "  2026-01-08 五金店\n      支出:return  -10 ¥\n      ; 换锁\n"
            "  2026-01-09 新商户\n      支出:unknown\n#+end_src\n")
    (setq loki-ledger--classify-recent '("支出:通勤"))
    (let ((positions (loki-ledger--classify-visible-positions)))
      (should (equal (mapcar (lambda (pos) (car (loki-ledger--classify-candidates pos)))
                             positions)
                     '("支出:餐饮" "支出:停车" "支出:维修" "支出:通勤")))
      (should (equal (cadr (loki-ledger--classify-candidates (car positions))) "支出:通勤")))))

(ert-deftest loki-ledger-test-investment-roi ()
  "按 Org 表格公式重算组合，分红计为收益，组合间调拨在合计中抵消。"
  (skip-unless (executable-find "hledger"))
  (require 'loki-ledger-investment)
  (let ((journal (concat
                  "commodity 1.00 ¥\n"
                  "account 资产:证券  ; 组合: 长期 (A+)\n"
                  "account 资产:债券  ; 组合: 稳健\n"
                  "account 收入:股息  ; 投资损益: 长期 (A+)\n\n"
                  "= acct:^收入:股息$\n    资产:证券    0 ¥\n\n"
                  "2026-01-01 开户\n    资产:证券    10 STOCK @ 100 ¥\n"
                  "    资产:债券    500 ¥\n    净值:开户\n\n"
                  "2026-03-31 分红\n    资产:银行    50 ¥\n    收入:股息\n\n"
                  "2026-04-30 调拨\n    资产:证券    -1 STOCK @ 100 ¥\n    资产:债券\n\n"
                  "P 2026-01-01 STOCK 100 ¥\nP 2026-06-30 STOCK 110 ¥\n")))
    (let ((loki-ledger-journal-directory (make-temp-file "loki-ledger-roi-" t)))
      (unwind-protect
          (progn
            (with-temp-file (expand-file-name "2026.ledger" loki-ledger-journal-directory)
              (insert journal))
            (with-temp-buffer
              (insert "| 项目 | 期初市值 | 净入金 | 期末市值 | 投资收益 | 年化 IRR | 区间 TWR | 年化 TWR |\n"
                      "|-\n| 长期 (A+) | | | | | | | |\n| 稳健 | | | | | | | |\n| 合计 | | | | | | | |\n"
                      "#+TBLFM: $2='(loki-ledger-roi $1 2026 :opening);E"
                      "::$3='(loki-ledger-roi $1 2026 :cashflow);E"
                      "::$4='(loki-ledger-roi $1 2026 :ending);E"
                      "::$5='(loki-ledger-roi $1 2026 :profit);E"
                      "::$6='(loki-ledger-roi $1 2026 :irr);E"
                      "::$7='(loki-ledger-roi $1 2026 :twr);E"
                      "::$8='(loki-ledger-roi $1 2026 :annual-twr);E\n")
              (delay-mode-hooks (org-mode))
              (goto-char (point-min))
              (forward-line 2)
              (let ((process (symbol-function 'loki-ledger--bill-process))
                    (calls 0))
                (cl-letf (((symbol-function 'loki-ledger--bill-process)
                           (lambda (&rest args)
                             (cl-incf calls)
                             (apply process args))))
                  (org-table-recalculate)
                  (should (= calls 7))
                  (should (equal (org-table-get 2 3) "-150.00 ¥"))
                  (should (equal (org-table-get 3 2) ""))
                  (org-table-recalculate t)
                  (should (= calls 28))))
              (should (equal (org-table-get 3 3) "100.00 ¥"))
              (should (equal (org-table-get 4 3) "-50.00 ¥"))
              (should (equal (org-table-get 4 5) "140.00 ¥"))))
        (delete-directory loki-ledger-journal-directory t)))))

(ert-deftest loki-ledger-test-pricedb-incremental ()
  "当天缺价可重查，净值公布后再执行跳过请求。"
  (require 'loki-ledger-pricedb)
  (let* ((asset '("基金A1" "基金" "000001.OF"))
         (days '("2026-12-04" "2026-12-07"))
         (today (cadr days))
         (manual (make-hash-table :test #'equal))
         (prices (make-hash-table :test #'equal))
         calls)
    (cl-letf (((symbol-function 'loki-ledger--pricedb-fetch)
               (lambda (_kind _id start end _today)
                 (push (cons start end) calls)
                 (if (= (length calls) 1)
                     '(("2026-12-04" "1.6233" "2026-12-04" nil))
                   '(("2026-12-07" "1.5843" "2026-12-07" nil))))))
      (loki-ledger--pricedb-refresh-asset asset days prices manual today)
      (should (equal (loki-ledger--price-quote-day (gethash (cons "基金A1" today) prices))
                     "2026-12-04"))
      (let ((rendered (loki-ledger--pricedb-render prices nil)))
        (should (string-match-p "报价日 2026-12-04" rendered))
        (setq prices (car (loki-ledger--pricedb-read rendered))))
      (loki-ledger--pricedb-refresh-asset asset days prices manual today)
      (should (equal (car calls) (cons today today)))
      (should (equal (loki-ledger--price-value (gethash (cons "基金A1" today) prices))
                     "1.5843"))
      (let ((rendered (loki-ledger--pricedb-render prices nil)))
        (loki-ledger--pricedb-refresh-asset asset days prices manual today)
        (should (= (length calls) 2))
        (should (= (hash-table-count prices) 2))
        (should (equal rendered (loki-ledger--pricedb-render prices nil)))))))

(ert-deftest loki-ledger-test-pricedb-holdings ()
  "查价按分录生效日和日终持仓决定。"
  (require 'loki-ledger-pricedb)
  (skip-unless (executable-find "hledger"))
  (let ((journal (concat "2026-01-01 买入\n    资产:权益  1 FUND @ 10 ¥\n    资产:现金\n"
                         "\n2026-01-10 卖出\n    资产:权益  -1 FUND @ 11 ¥  ; date:2026-01-09\n    资产:现金\n")))
    (let ((wanted (loki-ledger--pricedb-holdings journal '(("FUND" "基金" "000001"))
                                                 "2026" "2026-01-12")))
      (should (equal (gethash "FUND" wanted) '("2026-01-02"))))))

(ert-deftest loki-ledger-test-import-bill-undo ()
  "同时替换多个有引用的月块，一次撤销恢复导入前的文本。"
  (let ((org-mode-hook nil)
        (loki-ledger-bill-import-file (make-temp-file "loki-ledger-import-" nil ".hledger")))
    (unwind-protect
        (progn
          (with-temp-file loki-ledger-bill-import-file
            (insert "2026-02-01 * 二月新交易\n    ; 支付宝状态: 交易关闭\n"
                    "    资产:现金  2 ¥ ; 退款: 1 ¥\n    ; 卡号: 1135\n    收入:其他\n"
                    "2025-02-01 其他年度\n    资产:现金  1 ¥\n    收入:其他\n"
                    "2026-01-01=2026-02-01 一月新交易\n    资产:现金  1 ¥\n    收入:其他\n"))
          (with-temp-buffer
            (org-mode)
            (let ((buffer-file-name (expand-file-name "2026-账单.org" temporary-file-directory)))
              (buffer-enable-undo)
              (insert "#+name: January\n#+begin_src hledger\n  <<startup>>\n  <<pricedb>>\n\n"
                      "  2026-01-01 一月旧交易\n      资产:现金  3 ¥\n      收入:其他\n\n#+end_src\n"
                      "#+name: February\n#+begin_src hledger\n    <<January>>\n#+end_src\n"
                      "#+name: March\n#+begin_src hledger\n  <<February>>\n  2026-03-01 三月原记录\n#+end_src\n"
                      "* 导入前编辑\n")
              (loki-ledger-mode 1)
              (let ((before (buffer-string))
                    (last-command nil))
                (should (= 2 (loki-ledger-import-bill)))
                (should (string-search "  <<startup>>\n  <<pricedb>>\n\n  2026-01-01=2026-02-01 一月新交易\n      资产:现金"
                                       (buffer-string)))
                (should (string-search "    <<January>>\n    2026-02-01 * 二月新交易\n        资产:现金"
                                       (buffer-string)))
                (should (string-search "        资产:现金  2 ¥ ; 退款: 1 ¥, 卡号: 1135\n        收入:其他"
                                       (buffer-string)))
                (should (string-search "  <<February>>\n  2026-03-01 三月原记录" (buffer-string)))
                (should-not (string-search "一月旧交易" (buffer-string)))
                (should-not (string-search "其他年度" (buffer-string)))
                (should-not (string-search "支付宝状态" (buffer-string)))
                (should (eq (key-binding (kbd "C-z")) 'undo-only))
                (call-interactively (key-binding (kbd "C-z")))
                (should (equal before (buffer-string)))))))
      (delete-file loki-ledger-bill-import-file))))

(ert-deftest loki-ledger-test-xueqiu-start-date ()
  (let ((journal (concat "2026-09-22 定投\n"
                         "    ; 雪球订单: 10\n"
                         "    资产:权益:雪球基金:方案  0.00 基金 {2026-09-22} @@ 0.00 ¥\n"
                         "2026-09-29 定投\n"
                         "    ; 雪球订单: 11\n"
                         "    资产:权益:雪球基金:方案  0.00 基金 @@ 10 ¥\n"
                         "2026-10-13 定投\n"
                         "    ; 雪球订单: 21\n"
                         "    资产:权益:雪球基金:方案  0.00 基金 {2026-10-13} @@ 10 ¥\n"
                         "2026-10-20 定投\n"
                         "    ; 雪球订单: 22\n"
                         "    资产:权益:雪球基金:方案  2.00 基金 {2026-10-20} @@ 10 ¥\n"
                         "2026-11-03 其他交易\n")))
    (should (equal (loki-ledger-xueqiu-start-date "" "2026") "2026-01-01"))
    (should (equal (loki-ledger-xueqiu-start-date journal "2026") "2026-09-29"))
    (should (equal (sort (hash-table-keys (cdr (loki-ledger--xueqiu-index-orders journal))) #'string<)
                   '("11" "21")))
    (should (equal (loki-ledger-xueqiu-start-date
                    (replace-regexp-in-string "  0\\.00 基金" "  1.00 基金" journal) "2026")
                   "2026-10-20"))))

(ert-deftest loki-ledger-test-xueqiu-pending-leaves-buffer-intact ()
  (with-temp-buffer
    (insert ":PROPERTIES:\n:ID: 示例\n:END:\n#+TITLE: 账单\n* 原始数据\n")
    (let ((tick (buffer-chars-modified-tick)))
      (cl-letf (((symbol-function 'loki-ledger--bill-year) (lambda () "2026"))
                ((symbol-function 'loki-ledger--bill-journal) (lambda (_year) ""))
                ((symbol-function 'loki-ledger-xueqiu-generate-entries)
                 (lambda (_journal _start _end) '((pending_dates "2026-09-22")))))
        (should (= (loki-ledger-import-xueqiu) 0)))
      (should (= tick (buffer-chars-modified-tick))))))

(ert-deftest loki-ledger-test-xueqiu-last-entry-assertions ()
  (skip-unless (executable-find "hledger"))
  (let* ((earlier '((date . "2026-12-01") (id . "1")
                    (text . "2026-12-01 买入\n    资产:权益:雪球基金:三分法1  2 基金甲 @@ 20 ¥\n    资产:权益:雪球基金:三分法1  1 基金乙 @@ 10 ¥\n    资产:现金  -30 ¥")))
         (later (list '(date . "2026-12-02") '(id . "2")
                      (cons 'text
                            (string-join '("2026-12-02 买入"
                                           "    ; 雪球订单: 2"
                                           "    资产:权益:雪球基金:三分法1  1 基金甲 @@ 10 ¥ = 3 基金甲"
                                           "    资产:权益:雪球基金:三分法1  2 \"基金甲\" {2026-12-03} @@ 20 ¥ ; 原注释"
                                           "    资产:现金  -30 ¥") "\n"))))
         (entries (list later (copy-alist earlier)))
         (data '((orders ((id . "1") (plan . "三分法方案1"))
                         ((id . "2") (plan . "三分法方案1")))
                 (holdings ((plan . "三分法方案1")
                            (funds ((name . "基金甲") (shares . "5"))
                                   ((name . "基金乙") (shares . "1"))))))))
    (loki-ledger--xueqiu-assert-last-entry entries data "")
    (let* ((last-text (alist-get 'text (car entries)))
           (journal (concat "commodity 基金甲  ; lots:\ncommodity 基金乙  ; lots:\n"
                            (alist-get 'text (cadr entries)) "\n" last-text "\n")))
      (should (equal (cadr entries) earlier))
      (should (equal (split-string last-text "\n")
                     '("2026-12-02 买入"
                       "    ; 雪球订单: 2"
                       "    资产:权益:雪球基金:三分法1  1 基金甲 @@ 10 ¥ = 3 基金甲"
                       "    资产:权益:雪球基金:三分法1  2 \"基金甲\" {2026-12-03} @@ 20 ¥ = 5 \"基金甲\" ; 原注释"
                       "    资产:现金  -30 ¥")))
      (should (equal "" (loki-ledger--bill-process journal "hledger" "-f" "-" "check" "assertions")))
      (should-error (loki-ledger--bill-process
                     (string-replace "= 5" "= 6" journal) "hledger" "-f" "-" "check" "assertions")))))

(ert-deftest loki-ledger-test-xueqiu-convert ()
  (let* ((loki-ledger-xueqiu-bank-account "资产:现金:银行卡1234")
         (loki-ledger-xueqiu-payment-label "现金宝(某银行1234)")
         (data '((orders . (((date . "2026-09-29") (id . "100") (plan . "三分法方案1")
                             (action . "定投") (amount . "0.30")
                             (trades . (((name . "示例黄金（联接）") (code . "000001")
                                         (shares . "2.0001份") (amount . "0.10元")
                                         (date . "2026-09-30") (payment . "现金宝(某银行1234)"))
                                        ((name . "示例混合A") (code . "000002")
                                         (shares . "1.00份") (amount . "0.20元")
                                         (date . "2026-09-29") (payment . "现金宝(某银行1234)")))))))
                 (cash . (((date . "2026-09-29") (id . "200") (action . "现金宝充值")
                           (amount . "0.30") (last4 . "1234"))
                          ((date . "2026-09-29") (action . "现金宝买入基金")
                           (amount . "0.20") (last4 . "1234"))
                          ((date . "2026-09-29") (action . "现金宝买入基金")
                           (amount . "0.10") (last4 . "1234"))))))
         (fresh (loki-ledger--xueqiu-build-entries data "" (loki-ledger--xueqiu-index-orders "")))
         (text (alist-get 'text (car fresh)))
         (previous (string-join '("2026-09-29 雪球基金-三分法1-定投"
                                  "    ; 雪球订单: 100"
                                  "    资产:现金:银行卡1234  -0.30 ¥ = 12.34 ¥"
                                  "    资产:商品:雪球基金:三分法1  0.00 \"示例黄金(联接)\" @@ 0.10 ¥"
                                  "    资产:权益:雪球基金:三分法1  1.00 示例混合A {2026-09-29} @@ 0.20 ¥ = 1.00 示例混合A"
                                  "    资产:权益:雪球基金:三分法1  0.00 待确认基金 {2026-09-29} @@ 0.00 ¥") "\n"))
         (updated (loki-ledger--xueqiu-build-entries
                   data previous (loki-ledger--xueqiu-index-orders previous)))
         (complete (alist-get 'text (car updated))))
    (should (= (length fresh) 1))
    (should (string-search "    ; 雪球现金宝: 200" text))
    (should (string-search "2.0001 \"示例黄金(联接)\" {2026-09-30} @@ 0.10 ¥" text))
    (should-error (loki-ledger--xueqiu-cents "0.001元"))
    (should (equal (alist-get 'previous (car updated)) previous))
    (should (string-search "    资产:现金:银行卡1234  -0.30 ¥ = 12.34 ¥" complete))
    (should (string-search "2.0001 \"示例黄金(联接)\" {2026-09-30} @@ 0.10 ¥" complete))
    (should-not (string-search "待确认基金" complete))
    (should-not (loki-ledger--xueqiu-build-entries data complete (loki-ledger--xueqiu-index-orders complete)))
    (let ((mismatch (replace-regexp-in-string "@@ 0\\.10 ¥" "@@ 0.11 ¥" previous)))
      (should-error (loki-ledger--xueqiu-build-entries
                     data mismatch (loki-ledger--xueqiu-index-orders mismatch))))))

(ert-deftest loki-ledger-test-place-entries ()
  (skip-unless (executable-find "hledger"))
  (let ((org-mode-hook nil)
        (loki-ledger-journal-directory temporary-file-directory)
        (previous "2026-10-20 旧分录\n    资产:现金  10 ¥\n    收入:其他")
        (updated "2026-10-20 补录\n    资产:现金  10 ¥\n    收入:其他")
        (new "2026-10-15 新分录\n    资产:现金  1 ¥\n    收入:其他")
        (invalid "2026-10-21 错误断言\n    资产:现金  1 ¥ = 999 ¥\n    收入:其他"))
    (with-temp-buffer
      (org-mode)
      (let ((default-directory temporary-file-directory)
            (buffer-file-name (expand-file-name "loki-ledger-test.org" temporary-file-directory)))
        (insert "#+name: October\n#+begin_src hledger :tangle 2026.ledger\n"
                (replace-regexp-in-string "^" "  " previous) "\n#+end_src\n")
        (should (= 2 (loki-ledger-place-entries
                      (list (list (cons 'date "2026-10-20") (cons 'text updated)
                                  (cons 'previous previous))
                            (list (cons 'date "2026-10-15") (cons 'text new)))
                      "2026")))
        (let ((journal (loki-ledger--bill-journal "2026"))
              (before (buffer-string)))
          (should (string-search (concat (loki-ledger--bill-align-entry new) "\n"
                                         (loki-ledger--bill-align-entry updated))
                                 journal))
          (should-not (string-search previous journal))
          (should-error (loki-ledger-place-entries
                         (list (list (cons 'date "2026-10-21") (cons 'text invalid))) "2026"))
          (should (equal before (buffer-string)))
          (set-buffer-modified-p nil))))))

(ert-deftest loki-ledger-test-align-entry ()
  "用显示宽度对齐金额，并保留价格、断言和备注。"
  (let* ((entry (string-join
                 '("2026-11-23 买入"
                   "    ; 备注里有 @@ 1 ¥"
                   "    资产:现金  -31.00 ¥"
                   "    资产:现金:结算  0 ¥ = -31.00 ¥"
                   "    资产:基金甲  2 基金甲 {2026-11-23} @@   10.00 ¥ = 2 基金甲"
                   "    资产:基金乙  3 \"基金 @ 1 ¥ 份额\" @   7.125 ¥  ; 价格 @@ 99 ¥")
                 "\n"))
         (aligned (loki-ledger--bill-align-entry entry)))
    (pcase-let ((`(,_ ,comment ,cash ,assertion ,fund-a ,fund-b) (split-string aligned "\n")))
      (should (equal comment "    ; 备注里有 @@ 1 ¥"))
      (should (= (string-width (substring cash 0 (string-search "¥" cash)))
                 (string-width (substring assertion 0 (string-search "¥" assertion)))
                 51))
      (should (= (string-width (substring fund-a 0 (string-search ".00 ¥" fund-a)))
                 (string-width (substring fund-b 0 (string-search ".125 ¥" fund-b)))))
      (should (string-suffix-p "@@ 10.00 ¥ = 2 基金甲" fund-a))
      (should (string-suffix-p "@ 7.125 ¥  ; 价格 @@ 99 ¥" fund-b))
      (should (equal aligned (loki-ledger--bill-align-entry aligned))))))

(ert-deftest loki-ledger-test-calc ()
  "检查市值、损益、成本合计、账户前缀和符号反转。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (make-temp-file "loki-ledger-test-" t)))
    (unwind-protect
        (progn
          (write-region
           (concat "P 2026-01-02 UNIT 8.00 ¥\n"
                   "2026-01-01 买入甲\n    资产:投资:甲  2 UNIT @ 5.00 ¥\n    资产:现金\n    (跟踪:投资:成本:投资:甲)  10.00 ¥\n"
                   "2026-01-01 买入乙\n    资产:投资:乙  3 UNIT @ 4.00 ¥\n    资产:现金\n"
                   "2026-01-01 工资\n    资产:现金  80.00 ¥\n    收入:工资\n"
                   "2026-01-01 借款\n    资产:现金  20.00 ¥\n    债务:借款\n")
           nil (expand-file-name "2026.ledger" dir))
          (let ((loki-ledger-journal-directory dir))
            (should (equal (loki-ledger-calc "资产:现金" 2026) "78.00"))
            (should (equal (loki-ledger-calc "投资:甲" 2026 nil :prefix "资产") "16.00"))
            (should (equal (loki-ledger-calc "跟踪:投资:成本:投资:甲" 2026 :cost) "10.00"))
            (should (equal (loki-ledger-calc "资产:投资:甲" 2026 :value) "16.00"))
            (should (equal (loki-ledger-calc "资产:投资:甲/gain" 2026) "6.00"))
            (should (equal (loki-ledger-calc "收入:工资" 2026) "80.00"))
            (should (equal (loki-ledger-calc "债务:借款" 2026) "20.00"))
            (should (equal (loki-ledger-calc "^资产:投资:.@lots" 2026 :cost) "22.00"))
            (should (equal (loki-ledger-calc "^资产:投资:.@lots" 2026 :value) "40.00"))
            (should (equal (loki-ledger-calc "^资产:现金$" 2026 :cost) "78.00")))
          (should (equal (loki-ledger-calc "投资:甲/cost" 2026 nil :prefix "资产" :journal-dir dir) "10.00"))
          (should (equal (loki-ledger-calc "资产:投资:./cost" 2026 nil :journal-dir dir) "22.00")))
      (delete-directory dir t))))

(ert-deftest loki-ledger-test-investment-cash-flow ()
  "逐笔处理购置款、退款和净赎回，并跳过现金划转及内部调仓。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (make-temp-file "loki-ledger-cash-flow-test-" t)))
    (unwind-protect
        (progn
          (write-region
           (concat "account 收入:被动:资本利得  ; type: G\ncommodity FUND  ; lots:\n"
                   "\n2026-01-01 开户\n    资产:现金:银行卡  500 ¥\n    净值:期初\n"
                   "\n2026-01-02 买入\n    资产:权益:基金账户  10 FUND {10 ¥}\n    资产:现金:银行卡\n    (跟踪:投资:新增:基金账户)  900 ¥\n"
                   "\n2026-01-03 账户划转\n    资产:资金:券商  40 ¥\n    资产:现金:银行卡\n"
                   "\n2026-01-04 调仓并赎回\n    资产:权益:基金账户  -5 FUND {} @ 20 ¥\n    资产:债券:基金账户  2 NEXT @ 30 ¥\n    支出:维持性:服务费  5 ¥\n    资产:现金:银行卡  35 ¥\n"
                   "\n2026-01-05 内部调仓\n    资产:权益:基金账户  -1 FUND {} @ 20 ¥\n    资产:债券:基金账户  1 OTHER @ 20 ¥\n"
                   "\n2026-01-06 购置费用\n    资产:现金:银行卡  -102 ¥\n    支出:不动:房产:产证  80 ¥\n    支出:运费  22 ¥\n"
                   "\n2026-01-07 购置退款\n    资产:现金:银行卡  20 ¥\n    不动:房产\n"
                   "\n2026-01-08 银行利息\n    资产:现金:银行卡  2 ¥\n    收入:被动:利息\n"
                   "\n2026-01-09 贷款购置\n    资产:现金:银行卡  -10 ¥\n    资产:不动:房产  40 ¥\n    债务:贷款\n")
           nil (expand-file-name "2026.ledger" dir))
          (should
           (equal (loki-ledger-investment-cash-flow 2026 :journal-dir dir)
                  '(("分类" "项目" "金额" "来源") hline
                    ("新增投资" "基金账户" "100.00" "账本分录")
                    ("新增投资" "房产" "70.00" "账本分录")
                    ("投资赎回" "基金账户" "18.42" "账本分录")
                    ("资本利得" "基金账户" "16.58" "账本分录")
                    ("投资收益" "利息" "2.00" "账本分录")))))
      (delete-directory dir t))))

(provide 'loki-ledger-tests)

;;; loki-ledger-tests.el ends here
