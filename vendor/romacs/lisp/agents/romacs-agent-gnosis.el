;;; romacs-agent-gnosis.el --- Gnosis's agent API as Romacs MCP tools -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Gnosis's agent API v1 (lisp/packages/gnosis/gnosis-agent*.el) and
;; approval inbox (gnosis-inbox.el) exposed as five action-dispatched
;; MCP tools: `gnosis_study', `gnosis_tutor', `gnosis_content',
;; `gnosis_cards', and `gnosis_model'.  Each tool lazily loads only its
;; own Gnosis domain library on first call.
;;
;; All API v1 safety and authority invariants hold verbatim: native
;; human answering owns acceptance, nothing here grades or writes
;; review evidence, and opaque tokens keep exact Lisp cursors and
;; preview plans (the newest 256 are kept).  Results are API v1 plists
;; serialised with `json-serialize' (:false-object :false, :null-object nil).

;;; Code:
(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-agent-context)
(require 'romacs-agent-gnosis-rows)

(defvar gnosis-review--running)
(defvar gnosis-nodes-dir)
(declare-function gnosis--ensure-db "gnosis-db" ())
(declare-function gnosis-select "gnosis-db" (value table &optional restrictions flatten))
(declare-function gnosis-weak-nodes "gnosis-weak" (&optional node-ids threshold today))
(declare-function gnosis-leeches "gnosis-leech" (&key ids include-suspended all db))
(declare-function gnosis-inbox-check "gnosis-inbox" (drafts))
(declare-function gnosis-agent-romacs--current-node "gnosis-agent-romacs" ())
(declare-function gnosis-org-get-id "gnosis-org" ())
(declare-function gnosis-org-get-data--topic "gnosis-org" (&optional parsed-data))
(declare-function gnosis-model-explore-viewers "gnosis-model-explore" ())
(declare-function gnosis-model-explore-observe "gnosis-model-explore" (id))
(declare-function gnosis-agent-start-practice "gnosis-agent" (&key thema-ids topic-ids limit policy))
(declare-function gnosis-agent-start-practice-groups "gnosis-agent" (&key tags thema-groups limit policy))
(declare-function gnosis-agent-start-review-groups "gnosis-agent" (&key tags thema-groups limit))
(declare-function gnosis-agent-current-practice "gnosis-agent" ())
(declare-function gnosis-agent-status "gnosis-agent" (session-id))
(declare-function gnosis-agent-results "gnosis-agent" (session-id))
(declare-function gnosis-agent-resume "gnosis-agent" (session-id))
(declare-function gnosis-agent-cancel "gnosis-agent" (session-id))
(declare-function gnosis-agent-sessions "gnosis-agent" (&key connection limit cursor kind))
(declare-function gnosis-agent-start-review-session "gnosis-agent-review" (&key questions goal source))
(declare-function gnosis-agent-review-status "gnosis-agent-review" (session-id))
(declare-function gnosis-agent-review-results "gnosis-agent-review" (session-id))
(declare-function gnosis-agent-review-save-question "gnosis-agent-review" (session-id question-id))
(declare-function gnosis-agent-content-fetch "gnosis-agent-content" (ids))
(declare-function gnosis-agent-content-search "gnosis-agent-content" (&key text tag source-id limit cursor))
(declare-function gnosis-agent-content-vocabulary "gnosis-agent-content" (kind &key limit cursor))
(declare-function gnosis-agent-content-source "gnosis-agent-content" (id))
(declare-function gnosis-agent-content-encounter "gnosis-agent-content" ())
(declare-function gnosis-agent-content-preview "gnosis-agent-content" (owner changes))
(declare-function gnosis-agent-content-apply "gnosis-agent-content" (plan))
(declare-function gnosis-agent-content-create "gnosis-agent-content" (cards &key dry-run))
(declare-function gnosis-inbox-add "gnosis-inbox" (drafts))
(declare-function gnosis-inbox-file "gnosis-inbox" ())
(declare-function gnosis-inbox-entries "gnosis-inbox" (&optional state limit))
(declare-function gnosis-leech--close-requests "gnosis-leech" (id state &optional revision draft-key))
(declare-function gnosis-agent-model-status "gnosis-agent-model" ())
(declare-function gnosis-agent-model-scenes "gnosis-agent-model" ())
(declare-function gnosis-agent-model-describe "gnosis-agent-model" (resource))
(declare-function gnosis-agent-model-show "gnosis-agent-model" (resource &key view labels highlight))
(declare-function gnosis-agent-model-observe "gnosis-agent-model" (viewer))
(declare-function gnosis-agent-model-aim "gnosis-agent-model" (viewer &rest aim))
(declare-function gnosis-agent-model-display "gnosis-agent-model" (viewer display))
(declare-function gnosis-agent-model-close "gnosis-agent-model" (viewer))
(declare-function gnosis-agent-model-card-preview "gnosis-agent-model" (spec))
(declare-function gnosis-agent-model-card-save "gnosis-agent-model" (plan))

;;; Tokens

(defconst romacs-agent-gnosis--kept 256 "Tokens kept.")
(defvar romacs-agent-gnosis--tokens (make-hash-table :test #'equal) "Token to its exact Lisp value.")
(defvar romacs-agent-gnosis--ring (make-vector romacs-agent-gnosis--kept nil)
  "The kept tokens: a new one takes the slot of the oldest.")
(defvar romacs-agent-gnosis--count 0)

(defun romacs-agent-gnosis--token (value)
  "Return an opaque token standing for VALUE, or nil for a nil VALUE."
  (when value
    (let* ((slot (% romacs-agent-gnosis--count romacs-agent-gnosis--kept))
           (token (format "gnosis-%d-%d" (emacs-pid) (cl-incf romacs-agent-gnosis--count))))
      (when (aref romacs-agent-gnosis--ring slot)
        (remhash (aref romacs-agent-gnosis--ring slot) romacs-agent-gnosis--tokens))
      (aset romacs-agent-gnosis--ring slot token)
      (puthash token value romacs-agent-gnosis--tokens)
      token)))

(defun romacs-agent-gnosis--value-of (token)
  "Return the exact value TOKEN stands for, or nil when none was given."
  (cond ((memq token '(nil :null)) nil)
        ((gethash token romacs-agent-gnosis--tokens))
        (t (user-error "Unknown or expired token %S: start again" token))))

;;; JSON arguments to the API's types

(defun romacs-agent-gnosis--arg (arguments name)
  "Return ARGUMENTS' NAME, translating JSON null to nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defun romacs-agent-gnosis--req-string (arguments name)
  "Return required string field NAME from ARGUMENTS, or signal `user-error'."
  (let ((value (romacs-agent-gnosis--arg arguments name)))
    (unless (stringp value) (user-error "%s must be a string" name))
    value))

(defun romacs-agent-gnosis--session (arguments)
  "Return required session-id string from ARGUMENTS."
  (romacs-agent-gnosis--req-string arguments "session-id"))

(defun romacs-agent-gnosis--list (value predicate what)
  "Convert JSON array VALUE to a list whose elements satisfy PREDICATE.
WHAT names the field in error messages."
  (cond ((memq value '(nil :null)) nil)
        ((and (vectorp value) (cl-every predicate value)) (append value nil))
        (t (user-error "%s must be an array" what))))

(defun romacs-agent-gnosis--reverse-plist (plist)
  "Return PLIST with key/value pairs in reverse order."
  (let (out)
    (while plist (setq out (cl-list* (car plist) (cadr plist) out) plist (cddr plist)))
    out))

(defun romacs-agent-gnosis--data (value)
  "Convert JSON VALUE to API v1 data.
Objects become keyword plists in their own key order, arrays stay vectors,
null becomes nil, and false stays :false."
  (cond ((hash-table-p value)
         (let (plist)
           (maphash (lambda (key item)
                      (setq plist (cl-list* (intern (concat ":" key))
                                            (romacs-agent-gnosis--data item) plist)))
                    value)
           (romacs-agent-gnosis--reverse-plist plist)))
        ((vectorp value) (vconcat (mapcar #'romacs-agent-gnosis--data value)))
        ((eq value :null) nil)
        (t value)))

(defun romacs-agent-gnosis--record (object keys)
  "Convert JSON OBJECT to a keyword plist in KEYS order, refusing unknown keys."
  (unless (hash-table-p object) (user-error "Expected an object"))
  (maphash (lambda (key _)
             (unless (memq (intern (concat ":" key)) keys) (user-error "Unknown field %s" key)))
           object)
  (cl-loop for key in keys
           for name = (substring (symbol-name key) 1)
           unless (eq (gethash name object :absent) :absent)
           append (list key (romacs-agent-gnosis--data (gethash name object)))))

(defun romacs-agent-gnosis--policy (object)
  "Convert practice POLICY JSON object to an API v1 keyword plist."
  (when (hash-table-p object)
    (let ((plist (romacs-agent-gnosis--record
                  object '(:successes-required :successes-after-failure
                           :consecutive :max-attempts-per-thema))))
      (when (plist-member plist :consecutive)
        (setq plist (plist-put plist :consecutive (eq (plist-get plist :consecutive) t))))
      plist)))

(defun romacs-agent-gnosis--groups (value)
  "Convert JSON array-of-arrays VALUE into a list of integer ID lists."
  (mapcar (lambda (group) (romacs-agent-gnosis--list group #'integerp "Each thema group"))
          (romacs-agent-gnosis--list value #'vectorp "thema-groups")))

(defun romacs-agent-gnosis--records (value keys what)
  "Convert JSON array VALUE of objects into a vector of keyword plists.
KEYS lists allowed fields; WHAT names the field in error messages."
  (unless (vectorp value) (user-error "%s must be an array" what))
  (vconcat (mapcar (lambda (object) (romacs-agent-gnosis--record object keys)) value)))

(defconst romacs-agent-gnosis--change-keys
  '(:id :revision :add-tags :remove-tags :add-sources :remove-sources))

(defconst romacs-agent-gnosis--question-keys
  '(:id :type :question :answer :choices :reference-answer :rubric :hints :parathema :tags :source))

(defconst romacs-agent-gnosis--draft-keys
  '(:type :question :keimenon :answer :choices :hints :hypothesis :parathema
    :tags :aliases :rubric :kind :source :page :span :agent :reason
    :target :target-revision :image :regions :region :resource :policy :attribution))

;;; Results and registration

(defun romacs-agent-gnosis--json (result)
  "Serialize API v1 RESULT plist to a UTF-8 JSON string."
  (decode-coding-string (json-serialize result :false-object :false :null-object nil) 'utf-8))

(defun romacs-agent-gnosis--paged (result key)
  "Serialize RESULT with its continuation at KEY replaced by a token."
  (romacs-agent-gnosis--json
   (plist-put (copy-sequence result) key (romacs-agent-gnosis--token (plist-get result key)))))

(defun romacs-agent-gnosis--schema (actions properties)
  "Return closed object schema for ACTIONS enum and extra PROPERTIES."
  (let ((props (apply #'romacs-mcp--object
                      "instance" (romacs-mcp--object "type" "string")
                      "action" (romacs-mcp--object "type" "string" "enum" (vconcat actions))
                      (cl-loop for (name . type) in properties
                               append (list name (romacs-mcp--object "type" type))))))
    (romacs-mcp--object "type" "object" "properties" props
                        "required" ["action"] "additionalProperties" :false)))

(defun romacs-agent-gnosis--check-action-args (tool action arguments action-args)
  "Validate ACTION for TOOL and reject keys in ARGUMENTS outside ACTION-ARGS."
  (let ((entry (or (assoc action action-args) (user-error "Unknown %s action: %s" tool action)))
        bad)
    (maphash (lambda (key _)
               (unless (or (member key '("action" "instance")) (member key (cdr entry)))
                 (push key bad)))
             arguments)
    (when bad
      (user-error "Unsupported argument%s for %s action %s: %s"
                  (if (cdr bad) "s" "") tool action (mapconcat #'identity (sort bad #'string<) ", ")))))

(defun romacs-agent-gnosis--register (name description action-args properties handler)
  "Register consolidated Gnosis MCP tool NAME with ACTION-ARGS and HANDLER.
ACTION-ARGS maps each action name to its list of allowed argument keys."
  (romacs-mcp-register-tool
   name description (romacs-agent-gnosis--schema (mapcar #'car action-args) properties)
   (lambda (arguments)
     (romacs-mcp--instance arguments)
     (let ((action (romacs-agent-gnosis--req-string arguments "action")))
       (romacs-agent-gnosis--check-action-args name action arguments action-args)
       (let ((value (funcall handler action arguments)))
         (if (stringp value) value (romacs-agent-gnosis--json value)))))))

;;; Study tool (lazy-loads `gnosis-agent', `gnosis-weak', or `gnosis-leech')

(defun romacs-agent-gnosis--pos-limit (arguments)
  "Return optional positive integer `limit' from ARGUMENTS, or nil."
  (when-let* ((limit (romacs-agent-gnosis--arg arguments "limit")))
    (unless (and (integerp limit) (> limit 0)) (user-error "limit must be a positive integer"))
    limit))

(defun romacs-agent-gnosis--filter-weak-by-tag (nodes tag)
  "Filter weak NODES to items carrying TAG, recomputing counts and scores."
  (let ((allowed (make-hash-table :test #'eql)) out)
    (dolist (id (gnosis-select 'thema-id 'thema-tag `(= tag ,tag) t)) (puthash id t allowed))
    (dolist (node nodes)
      (when-let* ((items (seq-filter (lambda (it) (gethash (plist-get it :thema) allowed))
                                     (plist-get node :items))))
        (push (list :node (plist-get node :node) :title (plist-get node :title)
                    :themata (plist-get node :themata) :unscored (plist-get node :unscored)
                    :weak (length items) :score (plist-get (car items) :score) :items items)
              out)))
    (sort out (lambda (a b) (> (plist-get a :score) (plist-get b :score))))))

(defun romacs-agent-gnosis--study-weak (arguments)
  "Handle `gnosis_study' action `weak' with JSON ARGUMENTS."
  (require 'gnosis-weak)
  (let* ((topic (romacs-agent-gnosis--arg arguments "topic"))
         (topics (romacs-agent-gnosis--list (gethash "topic-ids" arguments) #'stringp "topic-ids"))
         (tag (romacs-agent-gnosis--arg arguments "tag"))
         (limit (romacs-agent-gnosis--pos-limit arguments))
         (nodes (gnosis-weak-nodes (append (and topic (list topic)) topics)
                                   (romacs-agent-gnosis--arg arguments "threshold")))
         (filtered (if tag (romacs-agent-gnosis--filter-weak-by-tag nodes tag) nodes)))
    (list :api-version 1 :total (length filtered)
          :nodes (vconcat (mapcar (lambda (n) (plist-put (copy-sequence n) :items (vconcat (plist-get n :items))))
                                  (if limit (seq-take filtered limit) filtered))))))

(defun romacs-agent-gnosis--leech-item (item)
  "Convert one `gnosis-leeches' ITEM plist to JSON-safe API v1 data."
  (let ((out (copy-sequence item)) (req (plist-get item :request)))
    (dolist (k '(:hypothesis :answer :aliases :tags :rejected))
      (setq out (plist-put out k (vconcat (plist-get item k)))))
    (setq out (plist-put out :suspended (if (plist-get item :suspended) t :false))
          out (plist-put out :reasons (vconcat (mapcar #'symbol-name (plist-get item :reasons))))
          out (plist-put out :recent-wrong
                         (vconcat (mapcar (lambda (w) (plist-put (copy-sequence w) :source
                                                                 (symbol-name (plist-get w :source))))
                                          (plist-get item :recent-wrong))))
          out (plist-put out :request
                         (and req (plist-put (copy-sequence req) :state (symbol-name (plist-get req :state))))))
    out))

(defun romacs-agent-gnosis--study-leeches (arguments)
  "Handle `gnosis_study' action `leeches' with JSON ARGUMENTS."
  (require 'gnosis-leech)
  (let* ((ids (romacs-agent-gnosis--list (gethash "thema-ids" arguments) #'integerp "thema-ids"))
         (tag (romacs-agent-gnosis--arg arguments "tag"))
         (topic (romacs-agent-gnosis--arg arguments "topic"))
         (limit (romacs-agent-gnosis--pos-limit arguments))
         (items (gnosis-leeches :ids ids :include-suspended (eq (gethash "include-suspended" arguments) t))))
    (when tag (setq items (seq-filter (lambda (it) (member tag (plist-get it :tags))) items)))
    (when topic
      (let ((linked (make-hash-table :test #'eql)))
        (dolist (src (gnosis-select 'source 'thema-links `(= dest ,topic) t))
          (puthash (if (stringp src) (string-to-number src) src) t linked))
        (setq items (seq-filter (lambda (it) (gethash (plist-get it :id) linked)) items))))
    (list :api-version 1 :total (length items)
          :items (vconcat (mapcar #'romacs-agent-gnosis--leech-item
                                  (if limit (seq-take items limit) items))))))

(defun romacs-agent-gnosis--study (action arguments)
  "Dispatch `gnosis_study' ACTION with JSON ARGUMENTS."
  (pcase action
    ("weak" (romacs-agent-gnosis--study-weak arguments))
    ("leeches" (romacs-agent-gnosis--study-leeches arguments))
    (_
     (require 'gnosis-agent)
     (pcase action
       ("start_practice"
        (gnosis-agent-start-practice
         :thema-ids (romacs-agent-gnosis--list (gethash "thema-ids" arguments) #'integerp "thema-ids")
         :topic-ids (romacs-agent-gnosis--list (gethash "topic-ids" arguments) #'stringp "topic-ids")
         :limit (romacs-agent-gnosis--arg arguments "limit") :policy (romacs-agent-gnosis--policy (gethash "policy" arguments))))
       ("start_practice_groups"
        (gnosis-agent-start-practice-groups
         :tags (romacs-agent-gnosis--list (gethash "tags" arguments) #'stringp "tags")
         :thema-groups (romacs-agent-gnosis--groups (gethash "thema-groups" arguments))
         :limit (romacs-agent-gnosis--arg arguments "limit") :policy (romacs-agent-gnosis--policy (gethash "policy" arguments))))
       ("start_review_groups"
        (gnosis-agent-start-review-groups
         :tags (romacs-agent-gnosis--list (gethash "tags" arguments) #'stringp "tags")
         :thema-groups (romacs-agent-gnosis--groups (gethash "thema-groups" arguments))
         :limit (romacs-agent-gnosis--arg arguments "limit")))
       ("current" (gnosis-agent-current-practice))
       ("status" (gnosis-agent-status (romacs-agent-gnosis--session arguments)))
       ("results" (gnosis-agent-results (romacs-agent-gnosis--session arguments)))
       ("resume" (gnosis-agent-resume (romacs-agent-gnosis--session arguments)))
       ("cancel" (gnosis-agent-cancel (romacs-agent-gnosis--session arguments)))
       ("sessions"
        (romacs-agent-gnosis--paged
         (gnosis-agent-sessions :connection (gnosis--ensure-db) :limit (or (romacs-agent-gnosis--arg arguments "limit") 10)
                                :cursor (romacs-agent-gnosis--value-of (gethash "cursor" arguments))
                                :kind (romacs-agent-gnosis--arg arguments "kind"))
         :next-cursor))
       (_ (user-error "Unknown gnosis_study action: %s" action))))))

(romacs-agent-gnosis--register
 "gnosis_study"
 "Manage Gnosis native practice and scheduled review sessions (never grades; human answers natively). \
Actions: start_practice (thema-ids or topic-ids, limit, optional policy), start_practice_groups (tags or \
thema-groups, limit, optional policy), start_review_groups (due items from tags or thema-groups, limit), \
current (active practice reservation or null), status (exact session-id: practice, due, or tutoring), \
results (per-item outcomes of practice or tutoring session-id), resume (schedule unfinished session-id), \
cancel (cancel pending/interrupted session-id keeping evidence), sessions (discover retained sessions: \
optional limit 1..50, cursor token, kind agent-review|practice|due), weak (weak nodes ordered weakest \
first: optional topic, topic-ids, tag, threshold, limit), leeches (failing leech cards with recent wrong \
answers and rework state: optional thema-ids, tag, topic, include-suspended, limit)."
 '(("start_practice" "thema-ids" "topic-ids" "limit" "policy")
   ("start_practice_groups" "tags" "thema-groups" "limit" "policy")
   ("start_review_groups" "tags" "thema-groups" "limit") ("current")
   ("status" "session-id") ("results" "session-id") ("resume" "session-id") ("cancel" "session-id")
   ("sessions" "limit" "cursor" "kind")
   ("weak" "topic" "topic-ids" "tag" "threshold" "limit")
   ("leeches" "thema-ids" "tag" "topic" "include-suspended" "limit"))
 '(("session-id" . "string") ("limit" . "integer") ("cursor" . "string") ("kind" . "string")
   ("policy" . "object") ("thema-ids" . "array") ("topic-ids" . "array") ("tags" . "array")
   ("thema-groups" . "array") ("tag" . "string") ("topic" . "string") ("threshold" . "number")
   ("include-suspended" . "boolean"))
 #'romacs-agent-gnosis--study)

;;; Tutor tool (lazy-loads `gnosis-agent-review')

(defun romacs-agent-gnosis--tutor (action arguments)
  "Dispatch `gnosis_tutor' ACTION with JSON ARGUMENTS."
  (require 'gnosis-agent-review)
  (pcase action
    ("start"
     (gnosis-agent-start-review-session
      :questions (romacs-agent-gnosis--records (gethash "questions" arguments) romacs-agent-gnosis--question-keys "questions")
      :goal (romacs-agent-gnosis--req-string arguments "goal") :source (romacs-agent-gnosis--req-string arguments "source")))
    ("status" (gnosis-agent-review-status (romacs-agent-gnosis--session arguments)))
    ("results" (gnosis-agent-review-results (romacs-agent-gnosis--session arguments)))
    ("save_question" (gnosis-agent-review-save-question (romacs-agent-gnosis--session arguments)
                                                        (romacs-agent-gnosis--req-string arguments "question-id")))
    (_ (user-error "Unknown gnosis_tutor action: %s" action))))

(romacs-agent-gnosis--register
 "gnosis_tutor"
 "Run local Gnosis tutoring sessions (native answering owns acceptance; no themata or grades created). \
Actions: start (questions array up to 128 records {id, type, question, answer[], choices[], \
reference-answer, rubric, hints[], parathema, tags[], source}, goal, source), status (session-id), \
results (transcript and outcomes for session-id), save_question (save question-id from paused session-id \
as an ordinary thema on explicit request)."
 '(("start" "questions" "goal" "source") ("status" "session-id")
   ("results" "session-id") ("save_question" "session-id" "question-id"))
 '(("session-id" . "string") ("question-id" . "string") ("questions" . "array")
   ("goal" . "string") ("source" . "string"))
 #'romacs-agent-gnosis--tutor)

;;; Content tool (lazy-loads `gnosis-agent-content')

(defun romacs-agent-gnosis--content-preview (arguments)
  "Preview content organization changes from ARGUMENTS and attach a plan token."
  (let* ((owner (romacs-agent-gnosis--req-string arguments "owner"))
         (changes (romacs-agent-gnosis--records (gethash "changes" arguments) romacs-agent-gnosis--change-keys "changes"))
         (normalized
          (vconcat (mapcar (lambda (c)
                             (if-let* ((srcs (plist-get c :add-sources)) ((vectorp srcs)))
                                 (plist-put c :add-sources (vconcat (mapcar (lambda (s) (if (listp s) s (user-error "add-sources holds objects"))) srcs)))
                               c))
                           changes)))
         (plan (gnosis-agent-content-preview owner normalized)))
    (romacs-agent-gnosis--json (append plan (list :plan-token (romacs-agent-gnosis--token plan))))))

(defun romacs-agent-gnosis--content (action arguments)
  "Dispatch `gnosis_content' ACTION with JSON ARGUMENTS."
  (require 'gnosis-agent-content)
  (pcase action
    ("search"
     (romacs-agent-gnosis--paged
      (gnosis-agent-content-search :text (or (romacs-agent-gnosis--arg arguments "text") "")
                                   :tag (romacs-agent-gnosis--arg arguments "tag") :source-id (romacs-agent-gnosis--arg arguments "source-id")
                                   :limit (or (romacs-agent-gnosis--arg arguments "limit") 100)
                                   :cursor (romacs-agent-gnosis--value-of (gethash "cursor" arguments)))
      :next))
    ("fetch"
     (let ((ids (gethash "ids" arguments)))
       (unless (vectorp ids) (user-error "ids must be an array"))
       (gnosis-agent-content-fetch (vconcat (romacs-agent-gnosis--list ids #'stringp "ids")))))
    ("vocabulary"
     (romacs-agent-gnosis--paged
      (gnosis-agent-content-vocabulary (romacs-agent-gnosis--req-string arguments "kind")
                                       :limit (or (romacs-agent-gnosis--arg arguments "limit") 100)
                                       :cursor (romacs-agent-gnosis--value-of (gethash "cursor" arguments)))
      :next))
    ("source" (gnosis-agent-content-source (romacs-agent-gnosis--req-string arguments "id")))
    ("encounter" (gnosis-agent-content-encounter))
    ("preview" (romacs-agent-gnosis--content-preview arguments))
    ("apply" (gnosis-agent-content-apply (romacs-agent-gnosis--value-of (romacs-agent-gnosis--req-string arguments "plan-token"))))
    (_ (user-error "Unknown gnosis_content action: %s" action))))

(romacs-agent-gnosis--register
 "gnosis_content"
 "Inspect and organize Gnosis content (tags, sources, search, atomic preview/apply). \
Actions: search (literal text, optional tag, source-id, limit, cursor token), fetch (decimal-string ids \
up to 500), vocabulary (kind \"tags\" or \"sources\", optional limit, cursor), source (indexed Org subtree \
by id), encounter (read-only metadata of running native encounter), preview (owner from fetch + changes \
[{id, revision, add-tags?, remove-tags?, add-sources?, remove-sources?}] -> plan + plan-token), \
apply (atomically apply plan-token)."
 '(("search" "text" "tag" "source-id" "limit" "cursor") ("fetch" "ids")
   ("vocabulary" "kind" "limit" "cursor") ("source" "id") ("encounter")
   ("preview" "owner" "changes") ("apply" "plan-token"))
 '(("ids" . "array") ("text" . "string") ("tag" . "string") ("source-id" . "string")
   ("kind" . "string") ("id" . "string") ("limit" . "integer") ("cursor" . "string")
   ("owner" . "string") ("changes" . "array") ("plan-token" . "string"))
 #'romacs-agent-gnosis--content)

;;; Cards tool (lazy-loads `gnosis-agent-content' or `gnosis-inbox')

(defun romacs-agent-gnosis--draft-strings (plist key)
  "Return PLIST's KEY vector as a list of strings, or nil."
  (when-let* ((value (plist-get plist key)))
    (romacs-agent-gnosis--list value #'stringp (substring (symbol-name key) 1))))

(defun romacs-agent-gnosis--draft (object)
  "Convert JSON draft OBJECT to a `gnosis-inbox-add' draft plist."
  (let* ((raw (romacs-agent-gnosis--record object romacs-agent-gnosis--draft-keys))
         (question (plist-get raw :question)) (keimenon (plist-get raw :keimenon))
         (type (plist-get raw :type)) (raw-target (plist-get raw :target))
         (occ-target (and (equal type "image-occlusion") (stringp raw-target)))
         (hyp-keys (cl-remove-if-not (lambda (k) (plist-get raw k)) '(:choices :hints :hypothesis))))
    (when (and question keimenon) (user-error "Supply question or keimenon, not both"))
    (when (cdr hyp-keys) (user-error "Supply at most one of choices, hints or hypothesis"))
    (list :type type :keimenon (or question keimenon)
          :hypothesis (and hyp-keys (romacs-agent-gnosis--draft-strings raw (car hyp-keys)))
          :answer (romacs-agent-gnosis--draft-strings raw :answer)
          :parathema (plist-get raw :parathema) :tags (romacs-agent-gnosis--draft-strings raw :tags)
          :aliases (romacs-agent-gnosis--draft-strings raw :aliases) :rubric (plist-get raw :rubric)
          :kind (plist-get raw :kind) :source (plist-get raw :source) :page (plist-get raw :page)
          :span (plist-get raw :span) :agent (plist-get raw :agent) :reason (plist-get raw :reason)
          :target (unless occ-target raw-target) :target-revision (plist-get raw :target-revision)
          :image (plist-get raw :image) :regions (plist-get raw :regions)
          :region (or (plist-get raw :region) (and occ-target raw-target))
          :resource (plist-get raw :resource) :policy (plist-get raw :policy)
          :attribution (plist-get raw :attribution))))

(defun romacs-agent-gnosis--close-rework-requests (drafts results)
  "Close pending leech requests for rework targets/revisions in DRAFTS/RESULTS."
  (let (items)
    (cl-mapc (lambda (draft result)
               (let ((target (plist-get draft :target)) (rev (plist-get draft :target-revision))
                     (key (plist-get result :key)))
                 (when (and (integerp target) (stringp rev) (not (string-empty-p rev)) (stringp key)
                            (member (plist-get draft :kind) '("rework-replace" "rework-split" "rework-annotate"))
                            (memq (plist-get result :status) '(added duplicate)))
                   (cl-pushnew (list target rev key) items :test #'equal))))
             drafts results)
    (when (and items (require 'gnosis-leech nil t))
      (dolist (item (nreverse items))
        (gnosis-leech--close-requests (nth 0 item) 'proposed (nth 1 item) (nth 2 item))))))

(defun romacs-agent-gnosis--draft-result (r)
  "Convert one inbox add/check result plist R to JSON-safe API v1 data."
  (let ((item (list :key (plist-get r :key) :status (symbol-name (plist-get r :status)))))
    (when-let* ((err (plist-get r :error))) (setq item (append item (list :error err))))
    (when-let* ((st (plist-get r :inbox-state))) (setq item (append item (list :inbox-state (symbol-name st)))))
    (when-let* ((ids (plist-get r :matches)))
      (setq item (append item (list :matches (vconcat (mapcar #'number-to-string ids))))))
    item))

(defun romacs-agent-gnosis--cards-drafts (arguments)
  "Read and convert nonempty `drafts' array from ARGUMENTS."
  (let ((raw (gethash "drafts" arguments)))
    (unless (and (vectorp raw) (> (length raw) 0))
      (user-error "drafts must be a nonempty array of draft objects"))
    (mapcar #'romacs-agent-gnosis--draft raw)))

(defun romacs-agent-gnosis--cards-propose (arguments)
  "Stage draft cards from ARGUMENTS into `gnosis-inbox' without opening the DB."
  (let* ((drafts (romacs-agent-gnosis--cards-drafts arguments))
         (results (gnosis-inbox-add drafts)))
    (romacs-agent-gnosis--close-rework-requests drafts results)
    (list :inbox (gnosis-inbox-file) :results (vconcat (mapcar #'romacs-agent-gnosis--draft-result results)))))

(defun romacs-agent-gnosis--inbox-item (entry)
  "Convert parsed inbox ENTRY plist to a JSON-safe API plist."
  (let ((thema (plist-get entry :thema)))
    (list :key (plist-get entry :key) :state (symbol-name (plist-get entry :state))
          :kind (plist-get entry :kind) :source (plist-get entry :source)
          :page (plist-get entry :page) :span (plist-get entry :span)
          :agent (plist-get entry :agent) :reason (plist-get entry :reason)
          :target (plist-get entry :target)
          :themata (when-let* ((ids (plist-get entry :themata))) (vconcat (mapcar #'number-to-string ids)))
          :type (and thema (downcase (nth 1 thema))) :question (and thema (nth 2 thema))
          :tags (and thema (vconcat (nth 6 thema))) :error (plist-get entry :error))))

(defun romacs-agent-gnosis--cards-inbox (arguments)
  "Inspect pending and recent proposals in `gnosis-inbox' from ARGUMENTS."
  (let* ((state-name (romacs-agent-gnosis--arg arguments "state"))
         (summary (gnosis-inbox-entries (and state-name (intern state-name))
                                        (or (romacs-agent-gnosis--arg arguments "limit") 50))))
    (list :inbox (plist-get summary :inbox) :counts (plist-get summary :counts)
          :total (plist-get summary :total)
          :items (vconcat (mapcar #'romacs-agent-gnosis--inbox-item (plist-get summary :entries))))))

(defun romacs-agent-gnosis--cards-check (arguments)
  "Validate draft cards and check inbox/DB duplicates from ARGUMENTS read-only."
  (let* ((check (gnosis-inbox-check (romacs-agent-gnosis--cards-drafts arguments)))
         (results (plist-get check :results))
         (counts (list :valid 0 :invalid 0 :in-inbox 0 :exact-duplicate 0 :similar 0)))
    (dolist (r results)
      (let ((k (intern (concat ":" (symbol-name (plist-get r :status))))))
        (setq counts (plist-put counts k (1+ (or (plist-get counts k) 0))))))
    (list :inbox (gnosis-inbox-file) :db-checked (if (plist-get check :db-checked) t :false)
          :counts counts :results (vconcat (mapcar #'romacs-agent-gnosis--draft-result results)))))

(defun romacs-agent-gnosis--cards (action arguments)
  "Dispatch `gnosis_cards' ACTION with JSON ARGUMENTS."
  (pcase action
    ("create"
     (require 'gnosis-agent-content)
     (let ((cards (gethash "cards" arguments)))
       (unless (vectorp cards) (user-error "cards must be an array of 1 to 500 records"))
       (gnosis-agent-content-create (vconcat (mapcar #'romacs-agent-gnosis--data cards))
                                    :dry-run (eq (gethash "dry-run" arguments) t))))
    ("propose" (require 'gnosis-inbox) (romacs-agent-gnosis--cards-propose arguments))
    ("check" (require 'gnosis-inbox) (romacs-agent-gnosis--cards-check arguments))
    ("inbox" (require 'gnosis-inbox) (romacs-agent-gnosis--cards-inbox arguments))
    (_ (user-error "Unknown gnosis_cards action: %s" action))))

(romacs-agent-gnosis--register
 "gnosis_cards"
 "Author Gnosis cards directly or via the learner approval inbox (Gnosis has no decks: use tags; \
model cards use gnosis_model). Actions: create (explicit user-authorized direct creation: cards array \
1..500 {type basic|double|mcq|cloze|mc-cloze|agent-eval|image-occlusion, question, answer[], choices[], \
hints[], image, regions[], region, resource, policy, parathema, rubric, aliases[], tags[], key}, \
optional dry-run; all-or-none and idempotent by key or content), propose (stage drafts array [{type, \
question, answer[], choices[]|hints[], image, regions[], region, resource, policy, parathema, tags[], \
aliases[], rubric, kind lecture|contrast|rework-replace|rework-split|rework-annotate, source, page, \
span, agent, reason, target, target-revision}] into inbox.org for learner approval), check (read-only \
validation and duplicate check for drafts array: valid, invalid, in-inbox, exact-duplicate, or similar), \
inbox (inspect pending/recent proposals: optional state pending|applied|rejected|duplicate, limit)."
 '(("create" "cards" "dry-run") ("propose" "drafts") ("check" "drafts") ("inbox" "state" "limit"))
 '(("cards" . "array") ("dry-run" . "boolean") ("drafts" . "array") ("state" . "string") ("limit" . "integer"))
 #'romacs-agent-gnosis--cards)

;;; Model tool (lazy-loads `gnosis-agent-model')

(defun romacs-agent-gnosis--model-card-preview (arguments)
  "Preview a model card from ARGUMENTS and attach a plan token."
  (dolist (req '("resource" "type" "target")) (romacs-agent-gnosis--req-string arguments req))
  (let* ((spec (cl-loop for key in '("resource" "type" "target" "question" "answer" "view" "cues" "alternates" "tags" "parathema")
                        for value = (romacs-agent-gnosis--arg arguments key)
                        when value append (list (intern (concat ":" key)) value)))
         (plan (gnosis-agent-model-card-preview spec)))
    (romacs-agent-gnosis--json (append plan (list :plan-token (romacs-agent-gnosis--token plan))))))

(defun romacs-agent-gnosis--model-aim (arguments)
  "Re-aim the viewer ARGUMENTS name by the aim fields they give."
  (apply #'gnosis-agent-model-aim (romacs-agent-gnosis--req-string arguments "viewer")
         (cl-loop for key in '("view" "labels" "highlight" "layers" "display")
                  for value = (gethash key arguments :absent)
                  unless (eq value :absent)
                  append (list (intern (concat ":" key)) (romacs-agent-gnosis--data value)))))

(defun romacs-agent-gnosis--model (action arguments)
  "Dispatch `gnosis_model' ACTION with JSON ARGUMENTS."
  (require 'gnosis-agent-model)
  (pcase action
    ("status" (gnosis-agent-model-status))
    ("scenes" (gnosis-agent-model-scenes))
    ("describe" (gnosis-agent-model-describe (romacs-agent-gnosis--req-string arguments "resource")))
    ("show" (gnosis-agent-model-show (romacs-agent-gnosis--req-string arguments "resource")
                                     :view (romacs-agent-gnosis--arg arguments "view") :labels (gethash "labels" arguments t)
                                     :highlight (romacs-agent-gnosis--arg arguments "highlight")))
    ("observe" (gnosis-agent-model-observe (romacs-agent-gnosis--req-string arguments "viewer")))
    ("aim" (romacs-agent-gnosis--model-aim arguments))
    ("display" (gnosis-agent-model-display (romacs-agent-gnosis--req-string arguments "viewer")
                                           (romacs-agent-gnosis--data (romacs-agent-gnosis--arg arguments "display"))))
    ("close" (gnosis-agent-model-close (romacs-agent-gnosis--req-string arguments "viewer")))
    ("card_preview" (romacs-agent-gnosis--model-card-preview arguments))
    ("card_save" (gnosis-agent-model-card-save (romacs-agent-gnosis--value-of (romacs-agent-gnosis--req-string arguments "plan-token"))))
    (_ (user-error "Unknown gnosis_model action: %s" action))))

(romacs-agent-gnosis--register
 "gnosis_model"
 "Inspect 3D Gnosis model scenes, drive native viewers, and author model cards (never grades). \
Actions: status (renderer availability and open viewers), scenes (managed scenes list), describe \
(validate resource HEX64/scene.json and list targets), show (open viewer for resource; optional view \
[yaw,pitch,zoom], labels bool, highlight target ids; opens beside the learner's windows), aim (re-aim \
an open viewer in place; any of view, labels, highlight, layers [{target,color}], display; omitted \
fields keep their state), display (set viewer's dissection: {hidden: ids, ghost: ids, colors: \
[{id,color}]}, ids are mesh ids or target ids; ghosts are click-through), observe (viewer state, \
camera, display and latest click observation), close (close viewer and free resources), \
card_preview (preview find|name model card on resource+target; optional question, answer, view, cues, alternates, tags, parathema -> plan + \
plan-token), card_save (save plan-token idempotently)."
 '(("status") ("scenes") ("describe" "resource") ("show" "resource" "view" "labels" "highlight")
   ("aim" "viewer" "view" "labels" "highlight" "layers" "display") ("display" "viewer" "display")
   ("observe" "viewer") ("close" "viewer")
   ("card_preview" "resource" "type" "target" "question" "answer" "view" "cues" "alternates" "tags" "parathema")
   ("card_save" "plan-token"))
 '(("resource" . "string") ("viewer" . "string") ("view" . "array") ("labels" . "boolean")
   ("highlight" . "array") ("layers" . "array") ("display" . "object") ("type" . "string") ("target" . "string") ("question" . "string")
   ("answer" . "string") ("cues" . "array") ("alternates" . "array") ("tags" . "array")
   ("parathema" . "string") ("plan-token" . "string"))
 #'romacs-agent-gnosis--model)

;;; Live context provider (lazy: never force-loads Gnosis)

(defun romacs-agent-gnosis--context-node ()
  "Return active Org node plist at point without loading Gnosis."
  (when-let* ((buf (window-buffer (selected-window))))
    (with-current-buffer buf
      (when (and (derived-mode-p 'org-mode) buffer-file-name)
        (cond
         ((and (featurep 'gnosis-agent-romacs) (fboundp 'gnosis-agent-romacs--current-node))
          (gnosis-agent-romacs--current-node))
         ((and (featurep 'gnosis-org) (fboundp 'gnosis-org-get-id))
          (when-let* ((id (gnosis-org-get-id)))
            (list :id id :title (or (ignore-errors (car (gnosis-org-get-data--topic)))
                                    (file-name-base buffer-file-name))
                  :file (expand-file-name buffer-file-name)))))))))

(defun romacs-agent-gnosis--context-models ()
  "Return summary vector of open 3D viewers when `gnosis-model-explore' is loaded."
  (when (and (featurep 'gnosis-model-explore) (fboundp 'gnosis-model-explore-viewers))
    (when-let* ((ids (gnosis-model-explore-viewers)))
      (vconcat
       (delq nil (mapcar (lambda (id)
                           (when-let* ((obs (ignore-errors (gnosis-model-explore-observe id))))
                             (list :viewer id :resource (plist-get obs :resource)
                                   :live (if (plist-get obs :live) t :false)
                                   :ready (if (plist-get obs :ready) t :false)
                                   :picks (or (plist-get obs :picks) 0))))
                         ids))))))

(defun romacs-agent-gnosis--context ()
  "Return live Gnosis context snapshot for `romacs_context'."
  (let ((node (romacs-agent-gnosis--context-node))
        (encounter (when (bound-and-true-p gnosis-review--running)
                     (when (or (fboundp 'gnosis-agent-content-encounter)
                               (and (featurep 'gnosis-review) (require 'gnosis-agent-content nil t)))
                       (gnosis-agent-content-encounter))))
        (models (romacs-agent-gnosis--context-models)))
    (append (and node (list :node node))
            (and encounter (list :encounter encounter))
            (and models (list :models models)))))

(romacs-agent-register-context-provider "gnosis" #'romacs-agent-gnosis--context)

;;; Study workspace directory hook (zero-Gnosis filesystem check)

(defconst romacs-agent-gnosis--study-note
  "Study workspace (Gnosis notes). Read any local AGENTS.md conventions before editing. \
Keep notes as Org files with stable `[[id:...][...]]' links. Stage flashcards for learner \
approval via `gnosis_cards` (`action: \"propose\"`, check duplicates first with `action: \"check\"`; \
never `create` unless explicitly asked); the learner reviews drafts in `M-x gnosis-inbox`. \
Use `gnosis_study`, `gnosis_content`, `gnosis_model`, and `romacs_context` for live study state."
  "Static directory note injected for agent sessions in `gnosis-nodes-dir'.")

;;;###autoload
(defun romacs-agent-gnosis-directory-extras (dir)
  "Return study workspace extras for an agent session started in DIR.
Pure filesystem check for `romacs-agent-directory-functions' that never
loads Gnosis runtime libraries."
  (let ((notes (if (boundp 'gnosis-nodes-dir) gnosis-nodes-dir (expand-file-name "Notes" "~"))))
    (when (and (stringp dir) (file-directory-p dir) (stringp notes) (file-directory-p notes))
      (let ((root (file-name-as-directory (expand-file-name notes))))
        (when (or (file-equal-p dir root) (file-in-directory-p dir root))
          (list :note romacs-agent-gnosis--study-note))))))

;;;###autoload
(add-hook 'romacs-agent-directory-functions #'romacs-agent-gnosis-directory-extras)

(provide 'romacs-agent-gnosis)
;;; romacs-agent-gnosis.el ends here
