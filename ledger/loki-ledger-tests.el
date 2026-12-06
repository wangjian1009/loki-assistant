;;; loki-ledger-tests.el --- loki-ledger 的测试 -*- lexical-binding: t; -*-

;;; Code:

(require 'ert)
(require 'loki-ledger)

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
