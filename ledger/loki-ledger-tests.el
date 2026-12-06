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
  "菜单选中导入时传递前缀参数，退出时结束操作。"
  (let (called)
    (cl-letf (((symbol-function 'loki-ledger-import-xueqiu)
               (lambda (prefix)
                 (interactive "P")
                 (push prefix called))))
      (let ((unread-command-events (list ?x)))
        (loki-ledger-menu '(4)))
      (let ((unread-command-events (list ?q)))
        (loki-ledger-menu))
      (should (equal called '((4)))))))

(ert-deftest loki-ledger-test-xueqiu-start-date ()
  (let ((journal (concat "2026-09-29 定投\n"
                         "    ; 雪球订单: 11\n"
                         "    资产:权益:雪球基金:方案  0.00 基金 {2026-09-29} @@ 10 ¥\n"
                         "2026-10-20 定投\n"
                         "    ; 雪球订单: 22\n"
                         "    资产:权益:雪球基金:方案  2.00 基金 {2026-10-20} @@ 10 ¥\n"
                         "2026-11-03 其他交易\n")))
    (should (equal (loki-ledger-xueqiu-start-date "" "2026") "2026-01-01"))
    (should (equal (loki-ledger-xueqiu-start-date journal "2026") "2026-09-29"))
    (should (equal (loki-ledger-xueqiu-start-date journal "2026" "2026-09-22") "2026-09-22"))
    (should (equal (loki-ledger-xueqiu-start-date
                    (replace-regexp-in-string "0\\.00 " "1.00 " journal) "2026")
                   "2026-10-20"))))

(ert-deftest loki-ledger-test-xueqiu-pending-cache ()
  (with-temp-buffer
    (insert ":PROPERTIES:\n:ID: 示例\n:END:\n#+TITLE: 账单\n* 原始数据\n")
    (let ((original (buffer-string)))
      (loki-ledger--xueqiu-save-pending "2026-09-22")
      (should (equal (loki-ledger--xueqiu-pending-date) "2026-09-22"))
      (should (string-prefix-p ":PROPERTIES:\n:ID: 示例\n:END:\n" (buffer-string)))
      (loki-ledger--xueqiu-save-pending "2026-10-01")
      (should (equal (loki-ledger--xueqiu-pending-date) "2026-10-01"))
      (let ((tick (buffer-chars-modified-tick)))
        (loki-ledger--xueqiu-save-pending "2026-10-01")
        (should (= tick (buffer-chars-modified-tick))))
      (loki-ledger--xueqiu-save-pending nil)
      (should (equal (buffer-string) original)))))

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
                                  "    资产:商品:雪球基金:三分法1  0.00 \"示例黄金(联接)\" {2026-09-29} @@ 0.10 ¥"
                                  "    资产:权益:雪球基金:三分法1  1.00 示例混合A {2026-09-29} @@ 0.20 ¥"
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
          (should (< (string-search new journal) (string-search updated journal)))
          (should-not (string-search previous journal))
          (should-error (loki-ledger-place-entries
                         (list (list (cons 'date "2026-10-21") (cons 'text invalid))) "2026"))
          (should (equal before (buffer-string)))
          (set-buffer-modified-p nil))))))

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
            (should (equal (loki-ledger-calc "投资:甲" 2026 :cost :project t) "10.00"))
            (should (equal (loki-ledger-calc "投资:甲" 2026 :value :project t) "16.00"))
            (should (equal (loki-ledger-calc "资产:投资:甲/gain" 2026) "6.00"))
            (should (equal (loki-ledger-calc "收入:工资" 2026) "80.00"))
            (should (equal (loki-ledger-calc "债务:借款" 2026) "20.00"))
            (should (equal (loki-ledger-calc "^资产:投资:.@lots" 2026 :cost :project t) "22.00"))
            (should (equal (loki-ledger-calc "^资产:投资:.@lots" 2026 :value :project t) "40.00"))
            (should (equal (loki-ledger-calc "^资产:现金$" 2026 :cost) "78.00")))
          (should (equal (loki-ledger-calc "投资:甲/cost" 2026 nil :prefix "资产" :journal-dir dir) "10.00"))
          (should (equal (loki-ledger-calc "资产:投资:./cost" 2026 nil :journal-dir dir) "22.00")))
      (delete-directory dir t))))

(provide 'loki-ledger-tests)

;;; loki-ledger-tests.el ends here
