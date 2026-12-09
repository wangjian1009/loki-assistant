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
        (should (re-search-forward "^\\* 健康 +:health:$" nil t))
        (should (= (current-column) 60))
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

(ert-deftest loki-assistant-health-test-lists-revisions-and-reads-one-day ()
  (loki-assistant-health-test--with-library
    (let* ((org-roam-dailies-directory "journal/")
           (org-roam-dailies-capture-templates
            '(("d" "日记" entry "* %?"
               :target (file+head "%<%Y-%m-%d>.org" "#+TITLE: 日记\n"))))
           (date "2026-12-04")
           (measurement '(:metric "blood_glucose" :time "09:41:39" :value "7.0"
                          :device-type "sinocare_sn" :device-id "SN-SYNC0001")))
      (should (= (loki-assistant-health-write date (list measurement)) 1))
      (let* ((days (alist-get 'days (loki-assistant-health--list-days)))
             (revision (alist-get 'revision (aref days 0)))
             (correction (plist-put (copy-sequence measurement) :value "7.4")))
        (should (= (length days) 1))
        (should-not (alist-get 'measurements (aref days 0)))
        (should (equal revision
                       (alist-get 'revision
                                  (loki-assistant-health--day date (loki-assistant-health-read date)))))
        (should (= (loki-assistant-health-write date (list correction)) 1))
        (should-error
         (loki-assistant-health-write
          date (list (plist-put (copy-sequence measurement) :base-value "7.0")))
         :type 'loki-assistant-daily-conflict)
        (let* ((updated (loki-assistant-health--day date (loki-assistant-health-read date)))
               (row (aref (alist-get 'measurements updated) 0)))
          (should-not (equal revision (alist-get 'revision updated)))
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
      (let* ((days (alist-get 'days (loki-assistant-health--list-days)))
             (day (loki-assistant-health--day date (loki-assistant-health-read date)))
             (measurements (alist-get 'measurements day)))
        (should (= (length days) 1))
        (should (equal (alist-get 'date (aref days 0)) date))
        (should (equal (alist-get 'revision (aref days 0)) (alist-get 'revision day)))
        (should (= (length measurements) 4))
        (should (equal (alist-get 'metric (aref measurements 0)) "body_weight"))
        (should (equal (alist-get 'value (aref measurements 0)) "70.25")))
      (with-temp-file first (insert (json-serialize (funcall records 8 70.5))))
      (with-temp-file mirror (insert (json-serialize (funcall records 10006 70.5))))
      (should (= (loki-assistant-health-import-huawei export) 1))
      (should (equal (mapcar (lambda (row) (plist-get row :value))
                             (loki-assistant-health-read date))
                     '("70.5" "69.8" "69.9" "68.75"))))))

(provide 'loki-assistant-health-tests)
;;; loki-assistant-health-tests.el ends here
