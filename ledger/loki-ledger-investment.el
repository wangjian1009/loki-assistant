;;; loki-ledger-investment.el --- 投资组合收益率 -*- lexical-binding: t; -*-

(require 'loki-ledger-bill)

;;;###autoload
(defun loki-ledger-roi (portfolio year measure)
  "读取 YEAR 年已导出的账本，返回 PORTFOLIO 的一项 ROI 指标 MEASURE。
PORTFOLIO 是组合标签值，“合计”选中所有组合。估值截至当天，
最晚为 YEAR 年末。金额省略货币符号。"
  (if (string-blank-p portfolio) ""
    (let* ((journal (expand-file-name (format "%s.ledger" year)
                                      loki-ledger-journal-directory))
           (begin (format "%s-01-02" year))
           ;; hledger 的 -e 不含当日。
           (tomorrow (format-time-string "%F" (time-add (current-time) (days-to-time 1))))
           (next-year (format "%d-01-01" (1+ year)))
           (end (if (string< tomorrow next-year) tomorrow next-year))
           (column (alist-get measure '((:opening . 3) (:cashflow . 4) (:ending . 5)
                                        (:profit . 6) (:irr . 7) (:twr . 8)
                                        (:annual-twr . 9))))
           (investment "tag:^组合$"))
      (unless column
        (user-error "未知的投资收益率指标 %s" measure))
      (unless (equal portfolio "合计")
        (let* ((pattern (replace-regexp-in-string
                         "[][.\\\\^$*+?(){}|]" (lambda (char) (concat "\\" char))
                         portfolio t t))
               (pattern (replace-regexp-in-string "[[:blank:]]" "[[:blank:]]" pattern t t)))
          (setq investment (concat investment "=^" pattern "$"))))
      (let* ((output (loki-ledger--bill-process
                      "" "hledger" "-f" journal "roi" "--pretty=no" "--color=no"
                      "--ignore-lots" "--auto" "-b" begin "-e" end
                      "--value=then,¥" (concat "--inv=" investment)
                      "--pnl=tag:^投资损益$"))
             (line (seq-find (lambda (row) (string-match-p "\\`| +1 +||" row))
                             (split-string output "\n")))
             (columns (and line (split-string line "|" t "[ \t]+"))))
        (unless (= (length columns) 10)
          (user-error "hledger roi 未返回 %s 的收益率数据" portfolio))
        (replace-regexp-in-string "[ \t]*¥[ \t]*" "" (nth column columns))))))

(provide 'loki-ledger-investment)

;;; loki-ledger-investment.el ends here
