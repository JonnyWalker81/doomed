;;; cal-move.el --- The feature older code requires for calendar motion  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; The calendar's motion commands (`calendar-forward-day', `calendar-goto-date'
;; and the rest) live in calendar-floater.el.  This file keeps
;; `(require 'cal-move)' working.

;;; Code:

(require 'calendar-floater)

(provide 'cal-move)

;;; cal-move.el ends here
