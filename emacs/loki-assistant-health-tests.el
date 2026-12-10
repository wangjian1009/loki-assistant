;;; loki-assistant-health-tests.el --- 健康日记回归测试 -*- lexical-binding: t; -*-

(require 'ert)
(require 'loki-assistant-health)

(defmacro loki-assistant-health-test--with-library (&rest body)
  "在临时 Org-roam 知识库中执行 BODY。"
  (declare (indent 0))
  `(let* ((root (make-temp-file "loki-health-test-" t))
          (org-roam-directory root)
          (org-roam-db-location (expand-file-name "roam.db" root))
          (org-roam-db--connection (make-hash-table :test 'equal))
          (org-roam-db-node-include-function (lambda () t))
          (org-id-locations (make-hash-table :test 'equal))
          (org-id-files nil)
          (org-capture-plist nil)
          (org-capture-last-stored-marker (make-marker)))
     (unwind-protect
         (progn ,@body)
       (org-roam-db--close-all)
       (dolist (buffer (buffer-list))
         (let ((file (buffer-local-value 'buffer-file-name buffer)))
           (when (and file (file-in-directory-p file root))
             (with-current-buffer buffer (set-buffer-modified-p nil))
             (kill-buffer buffer))))
       (delete-directory root t))))

(ert-deftest loki-assistant-health-test-writes-named-table ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%Y>/%<%m>/%<%F>.org" "#+TITLE: 日记\n"))))
           (org-tags-column -60)
           (date "2026-11-24")
           (file (expand-file-name "journal/2026/11/2026-11-24.org" root))
           (glucose '(:metric "blood_glucose" :time "09:41:39" :value "7.0"
                      :device-type "sinocare_sn" :device-id "SN-TEST1" :device-name "三诺"))
           (urate '(:metric "uric_acid" :time "09:41:39" :value "300"
                    :device-type "sinocare_sn" :device-id "SN-TEST1")))
      (should-not (loki-assistant-daily-read-block date "health"))
      (should (= (loki-assistant-health-write date (list glucose urate)) 2))
      (with-current-buffer (find-file-noselect file)
        (goto-char (point-min))
        (should (re-search-forward "^\\* 健康测量 +:health:$" nil t))
        (should (= (current-column) 60))
        (save-excursion
          (forward-line -1)
          (should (looking-at-p "^$")))
        (forward-line 1)
        (should (looking-at-p (regexp-quote "#+NAME: health_measurements")))
        (goto-char (point-max))
        (insert "\n说明。\n\n#+NAME: health_other\n| 内容 |\n| 保留 |\n\n** 子标题\n正文。\n")
        (save-buffer))
      (should (string-suffix-p "** 子标题\n正文。\n"
                              (loki-assistant-daily-read-block date "health")))
      (should (equal (car (loki-assistant-health-read date)) glucose))
      (should-error (loki-assistant-daily-update-block date "health" nil
                                                     (lambda (_) "* 越界标题\n"))
                    :type 'user-error)
      (should (= (loki-assistant-health-write date (list glucose urate)) 0))
      (should
       (= (loki-assistant-health-write
           date (list (plist-put (copy-sequence glucose) :value "7.2")
                      (plist-put (copy-sequence urate) :device-id "SN-TEST2")))
          2))
      (should (equal (mapcar (lambda (row) (plist-get row :value))
                             (loki-assistant-health-read date))
                     '("7.2" "300" "300")))
      (with-temp-buffer
        (insert-file-contents file)
        (should (= (how-many "^#\\+NAME: health_measurements$") 1))
        (should (= (how-many "09:41:39") 3))
        (should (= (how-many "\\[\\[health:sinocare_sn/SN-TEST1\\]") 2))
        (should (search-forward "7.2 mmol/L" nil t))
        (should-not (search-forward "7.0 mmol/L" nil t))
        (should (search-forward "说明。\n\n#+NAME: health_other\n| 内容 |\n| 保留 |\n\n** 子标题\n正文。" nil t))))))

(ert-deftest loki-assistant-health-test-today-block-keeps-capture-time ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?\n%U\n%a"
               :target (file+head "%<%F>.org" "#+TITLE: 日记\n"))))
           (date "2026-12-10")
           (now (encode-time 0 47 13 10 12 2026))
           (created (format-time-string (org-time-stamp-format t t) now))
           (measurement '(:metric "blood_glucose" :time "09:41:39" :value "7.0"
                          :device-type "sinocare_sn" :device-id "SN-TEST1")))
      (cl-letf (((symbol-function 'current-time) (lambda () now)))
        (should (= (loki-assistant-health-write date (list measurement)) 1))
        (should (string-prefix-p
                 (concat created "\n#+NAME: health_measurements\n")
                 (loki-assistant-daily-read-block date "health" "健康测量")))
        (setq now (time-add now 60))
        (let ((body (concat (format-time-string (org-time-stamp-format t t) now) "\n正文。\n")))
          (should (equal (loki-assistant-daily-update-block
                          date "test" "新块" (lambda (_) "正文。\n"))
                         body))
          (should (equal (loki-assistant-daily-read-block date "test" "新块") body)))
        (should (= (loki-assistant-health-write
                    date (list (plist-put (copy-sequence measurement) :value "7.2"))) 1))
        (should (equal (plist-get (car (loki-assistant-health-read date)) :value) "7.2"))
        (let ((body (loki-assistant-daily-read-block date "health" "健康测量")))
          (should (string-prefix-p (concat created "\n") body))
          (should (= (loki-assistant-health-write
                      date (list (plist-put (copy-sequence measurement) :value "7.2"))) 0))
          (should (equal (loki-assistant-daily-read-block date "health" "健康测量") body)))))))

(ert-deftest loki-assistant-health-test-request-replays-without-another-row ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%Y-%m-%d>.org" "#+TITLE: 日记\n"))))
           (date "2026-12-04")
           (payload (expand-file-name "request.json" root)))
      (with-temp-file payload
        (insert (json-serialize
                 `((date . ,date)
                   (measurements . [((metric . "blood_glucose") (time . "09:41:39")
                                     (value . "7.0") (device_type . "sinocare_sn")
                                     (device_id . "SN-SYNC0001"))])))))
      (dotimes (attempt 2)
        (let ((response
               (json-parse-string
                (decode-coding-string
                 (base64-decode-string (loki-assistant-health-request payload)) 'utf-8)
                :object-type 'alist)))
          (should (= (alist-get 'changed (alist-get 'result response)) (- 1 attempt)))))
      (let ((measurements (loki-assistant-health-read date)))
        (should (= (length measurements) 1))
        (should (equal (plist-get (car measurements) :device-id) "SN-SYNC0001"))))))

(ert-deftest loki-assistant-health-test-lists-dates-and-reads-one-day ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%Y-%m-%d>.org" "#+TITLE: 日记\n"))))
           (date "2026-12-04")
           (measurement '(:metric "blood_glucose" :time "09:41:39" :value "7.0"
                          :device-type "sinocare_sn" :device-id "SN-SYNC0001")))
      (should (= (loki-assistant-health-write date (list measurement)) 1))
      (let* ((days (loki-assistant-health--read-days date date))
             (correction (plist-put (copy-sequence measurement) :value "7.4")))
        (should (= (length days) 1))
        (should (equal (alist-get 'date (aref days 0)) date))
        (should (equal (alist-get 'workouts (aref days 0)) []))
        (should (equal (loki-assistant-health--read-days nil "2026-12-03") []))
        (should (= (loki-assistant-health-write date (list correction)) 1))
        (should-error
         (loki-assistant-health-write
          date (list (plist-put (copy-sequence measurement) :base-value "7.0")))
         :type 'loki-assistant-daily-conflict)
        (let* ((updated (loki-assistant-health--day date (loki-assistant-health-read date)))
               (row (aref (alist-get 'measurements updated) 0)))
          (should (equal (alist-get 'value row) "7.4")))))))

(ert-deftest loki-assistant-health-test-imports-huawei-weight-repeatedly ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%F>.org" "#+TITLE: 日记\n"))))
           (export (expand-file-name "export" root))
           (detail (expand-file-name "Health detail data & description" export))
           (date "2025-12-02")
           (records
            (lambda (type weight)
              (vconcat
               (cl-loop for (device time value) in
                        `((1101 1764605400000 ,weight)
                          (1101 1764605401000 69.8)
                          (2202 1764605400000 69.9))
                        collect
                        `((type . ,type) (deviceCode . ,device) (timeZone . "+0800")
                          (samplePoints .
                           [((key . "WEIGHT_BODYFAT_BROAD")
                             (startTime . ,time)
                             (value . ,(json-serialize `((bodyWeight . ,value)))))]))))))
           (first (expand-file-name "health detail data1_0.json" detail))
           (mirror (expand-file-name "health detail data2_0.json" detail)))
      (make-directory detail t)
      (with-temp-file first (insert (json-serialize (funcall records 8 70.25))))
      (with-temp-file mirror (insert (json-serialize (funcall records 10006 70.25))))
      (with-temp-file (expand-file-name "health detail data3_0.json" detail)
        (insert
         (json-serialize
          [((type . 6) (deviceCode . 1101) (timeZone . "+0800")
            (samplePoints . [((key . "WEIGHT_BODYWEIGHT")
                              (startTime . 1764605402000)
                              (value . "68.75"))]))])))
      (should (= (loki-assistant-health-import-huawei export) 4))
      (let* ((measurements (loki-assistant-health-read date))
             (row (car measurements)))
        (should (equal row '(:metric "body_weight" :time "00:10:00" :value "70.25"
                             :device-type "huawei_health" :device-id "1101"
                             :device-name "运动健康")))
        (should (equal (mapcar (lambda (measurement)
                                 (list (plist-get measurement :time)
                                       (plist-get measurement :device-id)))
                               measurements)
                       '(("00:10:00" "1101") ("00:10:01" "1101")
                         ("00:10:00" "2202") ("00:10:02" "1101")))))
      (should (= (loki-assistant-health-import-huawei export) 0))
      (let* ((days (loki-assistant-health--read-days nil nil))
             (measurements (alist-get 'measurements (aref days 0))))
        (should (= (length days) 1))
        (should (equal (alist-get 'date (aref days 0)) date))
        (should (= (length measurements) 4))
        (should (equal (alist-get 'metric (aref measurements 0)) "body_weight"))
        (should (equal (alist-get 'value (aref measurements 0)) "70.25")))
      (with-temp-file first (insert (json-serialize (funcall records 8 70.5))))
      (with-temp-file mirror (insert (json-serialize (funcall records 10006 70.5))))
      (should (= (loki-assistant-health-import-huawei export) 1))
      (should (equal (mapcar (lambda (row) (plist-get row :value))
                             (loki-assistant-health-read date))
                     '("70.5" "69.8" "69.9" "68.75"))))))

(ert-deftest loki-assistant-health-test-imports-huawei-workouts-repeatedly ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (coding-system-for-write 'utf-8-unix)
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%F>.org" "#+TITLE: 日记\n"))))
           (export (expand-file-name "export" root))
           (motion (expand-file-name "Motion path detail data & description" export))
           (file (expand-file-name "motion path detail data1_0.json" motion))
           (date "2025-12-01")
           (measurement '(:metric "steps" :time "" :value "3000"
                          :device-type "huawei_health" :device-id "" :device-name "运动健康"))
           (workout '((type . 30001) (subType . 5) (timeZone . "+0800")
                      (startTime . 1764604799123) (endTime . 1764604919456)
                      (detailData . "轨迹明细")))
           (summary '((totalTime . 61234) (totalDistance . 1250) (totalCalories . 72000)
                      (avgHeartRate . 0) (maxHeartRate . 138) (abnormalTrack . 0)))
           (with-summary (lambda (row stats)
                           (cons (cons 'summaryData (json-serialize stats)) row)))
           (abnormal (funcall with-summary
                              '((type . 30001) (subType . 4) (timeZone . "+0800")
                                (startTime . 1764604798000) (endTime . 1764604919456))
                              '((abnormalTrack . 1)))))
      (make-directory motion t)
      (with-temp-file file
        (insert (json-serialize (vector (funcall with-summary workout summary) abnormal))))
      (should (= (loki-assistant-health-write date (list measurement)) 1))
      (loki-assistant-daily-update-block
       date "health" "健康测量" (lambda (body) (concat body "\n** 子标题\n说明。\n")))
      (should (= (loki-assistant-health-import-huawei export) 1))
      (let ((body (loki-assistant-daily-read-block date "health" "锻炼")))
        (should (equal (loki-assistant-health--huawei-workout-type 257) "户外步行"))
        (should (= (loki-assistant-health-import-huawei motion) 0))
        (should (equal (loki-assistant-daily-read-block date "health" "锻炼") body))
        (should (string-suffix-p "** 子标题\n说明。\n\n"
                                 (loki-assistant-daily-read-block date "health" "健康测量")))
        (should-not (string-match-p "health_workouts"
                                    (loki-assistant-daily-read-block date "health" "健康测量")))
        (should-not (string-match-p "轨迹明细" body)))
      (with-temp-file (expand-file-name "motion path detail data2_0.json" motion)
        (insert (json-serialize
                 (vector (funcall with-summary
                                  (cons '(modifiedTime . 1764604919456) workout)
                                  (cons '(totalCalories . 75000) (remq (assq 'totalCalories summary) summary)))))))
      (should (= (loki-assistant-health-import-huawei export) 1))
      (should (= (loki-assistant-health-import-huawei export) 0))
      (should (equal (loki-assistant-health-read date) (list measurement)))
      (should-not (loki-assistant-daily-read-block "2025-12-02" "health" "锻炼"))
      (let* ((request (expand-file-name "health-request.json" root))
             (read-response
              (lambda (data)
                (with-temp-file request (insert (json-serialize data)))
                (alist-get 'result
                           (json-parse-string
                            (decode-coding-string
                             (base64-decode-string (loki-assistant-health-request request)) 'utf-8)
                            :object-type 'alist))))
             (day (funcall read-response `((operation . "read_full_day") (date . ,date))))
             (days (funcall read-response `((operation . "read_days") (from . ,date) (through . ,date)))))
        (should (equal days (vector day)))
        (should (equal (alist-get 'date day) date))
        (should (equal (alist-get 'value (aref (alist-get 'measurements day) 0)) "3000"))
        (should (equal (alist-get 'energy (aref (alist-get 'workouts day) 0)) "75 kcal"))
        (should (equal
                 (funcall read-response '((operation . "read_full_day") (date . "2025-12-02")))
                 '((date . "2025-12-02") (measurements . []) (workouts . [])))))
      (loki-assistant-health--with-content (loki-assistant-daily-read-block date "health" "锻炼")
        (let ((table (loki-assistant-health--table-element loki-assistant-health--workout-table)))
          (goto-char (org-element-property :post-affiliated table))
          (should
           (equal (cdr (org-table-to-lisp))
                  '(hline ("户外步行" "23:59:59.123" "2025-12-02 00:01:59.456"
                           "00:01:01.234" "1.25 km" "75 kcal" "" "138 bpm"
                           "[[health:huawei_health][运动健康]]")))))))))

(provide 'loki-assistant-health-tests)
;;; loki-assistant-health-tests.el ends here
