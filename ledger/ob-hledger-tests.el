;;; ob-hledger-tests.el --- ob-hledger 的测试 -*- lexical-binding: t; -*-

;;; Commentary:

;; ob-hledger 的单元测试。纯逻辑测试不依赖 hledger 二进制；
;; 执行类测试在临时目录构造 fixture 账本，缺少 hledger 时跳过。

;;; Code:

(require 'ert)
(require 'ob-hledger)

;;;; 纯逻辑：include 改写

(ert-deftest ob-hledger-test-expand-includes-line-start ()
  "只改写行首 include；注释行和缩进行保持原样。"
  (should (equal (ob-hledger--expand-includes "include a.ledger" "/tmp/x/")
                 "include /tmp/x/a.ledger"))
  (should (equal (ob-hledger--expand-includes "; include a.ledger" "/tmp/x/")
                 "; include a.ledger"))
  (should (equal (ob-hledger--expand-includes "  include a.ledger" "/tmp/x/")
                 "  include a.ledger")))

(ert-deftest ob-hledger-test-expand-includes-relative ()
  "相对路径按 org 文件所在目录展开。"
  (should (equal (ob-hledger--expand-includes
                  "include ../../finance/ledger/2025.ledger"
                  "/home/u/org-roam/personal/2025/")
                 "include /home/u/org-roam/finance/ledger/2025.ledger")))

(ert-deftest ob-hledger-test-expand-includes-multi-and-space ()
  "多行多处 include、尾随空白与含空格路径。"
  (should (equal (ob-hledger--expand-includes
                  "2026-01-01 交易\ninclude a.ledger  \ninclude my journal.ledger\n"
                  "/tmp/x/")
                 "2026-01-01 交易\ninclude /tmp/x/a.ledger\ninclude /tmp/x/my journal.ledger\n")))

;;;; 纯逻辑：CSV 解析

(ert-deftest ob-hledger-test-parse-csv-line ()
  "CSV 字段解析：普通、引号包裹、内嵌逗号与 \"\" 转义。"
  (should (equal (ob-hledger--parse-csv-line "a,b,c") '("a" "b" "c")))
  (should (equal (ob-hledger--parse-csv-line "\"a,b\",c") '("a,b" "c")))
  (should (equal (ob-hledger--parse-csv-line "\"he said \"\"hi\"\"\",x")
                 '("he said \"hi\"" "x")))
  (should (equal (ob-hledger--parse-csv-line "") '(""))))

(ert-deftest ob-hledger-test-csv-to-table ()
  "多行 CSV 转为行列表。"
  (should (equal (ob-hledger--csv-to-table
                  "\"accounts\",\"amount\"\n\"资产:现金\",\"1.00 ¥\"\n")
                 '(("accounts" "amount")
                   ("资产:现金" "1.00 ¥")))))

(ert-deftest ob-hledger-test-split-command-line-preserves-regexp-or ()
  "cmdline 中的正则 OR 保持为同一个 hledger 参数。"
  (should (equal
           (ob-hledger--split-command-line
            "register \\(长债\\|债权\\):王政争:孙总贷款:20220317 -w 130")
           '("register" "(长债|债权):王政争:孙总贷款:20220317" "-w" "130")))
  (should (equal
           (ob-hledger--split-command-line
            "register '(长债|债权):王政争:孙总贷款:20220317' -w 130")
           '("register" "(长债|债权):王政争:孙总贷款:20220317" "-w" "130"))))

(ert-deftest ob-hledger-test-table-requires-csv ()
  ":results table 未携带 -O csv 时报 user-error，且不依赖 hledger。"
  (should-error (org-babel-execute:hledger
                 "" '((:results . "table") (:cmdline . "bal '-O csv'")))
                :type 'user-error))

;;;; 执行组：需要本机 hledger

(ert-deftest ob-hledger-test-execute-bal ()
  "fixture 账本执行 bal，include 相对 default-directory 改写生效。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (file-name-as-directory (make-temp-file "ob-hledger-test-" t))))
    (unwind-protect
        (progn
          (write-region "2026-01-01 测试\n    资产:现金  100.00 ¥\n    收入:工资\n"
                        nil (expand-file-name "t.ledger" dir))
          (let* ((default-directory dir)
                 (result (org-babel-execute:hledger
                          "include t.ledger\n"
                          '((:results . "output") (:cmdline . "bal")))))
            (should (string-match-p "100.00" result))))
      (delete-directory dir t))))

(ert-deftest ob-hledger-test-execute-quoted-cmdline ()
  "cmdline 中的单引号按 shell 语义剥离，查询只命中目标账户。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (file-name-as-directory (make-temp-file "ob-hledger-test-" t))))
    (unwind-protect
        (progn
          (write-region
           "2026-01-01 甲\n    跟踪:事务:甲  10.00 ¥\n    资产:现金\n2026-01-02 乙\n    跟踪:事务:乙  20.00 ¥\n    资产:现金\n"
           nil (expand-file-name "t.ledger" dir))
          (let* ((default-directory dir)
                 (result (org-babel-execute:hledger
                          "include t.ledger\n"
                          '((:results . "output")
                            (:cmdline . "bal '^跟踪:事务:甲'")))))
            (should (string-match-p "10.00" result))
            (should-not (string-match-p "20.00" result))))
      (delete-directory dir t))))

(ert-deftest ob-hledger-test-execute-error ()
  "非零退出抛 error 且携带失败信息，不再静默。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (file-name-as-directory (make-temp-file "ob-hledger-test-" t))))
    (unwind-protect
        (progn
          (write-region
           "2026-01-01 不平衡\n    资产:现金  1.00 ¥\n    收入:工资  2.00 ¥\n"
           nil (expand-file-name "t.ledger" dir))
          (let* ((default-directory dir)
                 (err (should-error
                       (org-babel-execute:hledger
                        "include t.ledger\n"
                        '((:results . "output") (:cmdline . "bal")))
                       :type 'error)))
            (should (string-match-p "hledger 执行失败" (error-message-string err)))
            (should (string-match-p "unbalanced" (error-message-string err)))))
      (delete-directory dir t))))

(ert-deftest ob-hledger-test-execute-table ()
  ":results table 配合 -O csv 由 Org 插入表格。"
  (skip-unless (executable-find "hledger"))
  (let ((dir (file-name-as-directory (make-temp-file "ob-hledger-test-" t))))
    (unwind-protect
        (progn
          (write-region "2026-01-01 测试\n    资产:现金  100.00 ¥\n    收入:工资\n"
                        nil (expand-file-name "t.ledger" dir))
          (with-temp-buffer
            (let ((default-directory dir)
                  (org-confirm-babel-evaluate nil))
              (org-mode)
              (insert "#+begin_src hledger :cmdline bal -O csv :results table\n"
                      "include t.ledger\n#+end_src\n")
              (goto-char (point-min))
              (org-babel-execute-src-block)
              (goto-char (org-babel-where-is-src-block-result))
              (forward-line 1)
              (should (org-at-table-p))
              (should (member '("资产:现金" "100.00 ¥") (org-table-to-lisp))))))
      (delete-directory dir t))))

(provide 'ob-hledger-tests)

;;; ob-hledger-tests.el ends here
