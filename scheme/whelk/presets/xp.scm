;; whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

;;; Commentary:
;;
;; A taskbar in the Windows XP arrangement: Start at the left, the open windows
;; as buttons in the middle, the notification area and a 24-hour clock at the
;; right, on Luna blue.  It is a preset of ordinary whelk modules, not a
;; separate program: (tasks-module) lists every window, grouped by workspace,
;; through the session's own IPC on niri, sway, Hyprland and X11.
;;
;; A click focuses a window and the middle button closes it, the two gestures an
;; XP taskbar has.  The row folds by priority when it runs out of room: the
;; clock and the notification area are kept, the task buttons are not.

;;; Code:

(define-module (whelk presets xp)
  #:use-module (whelk menu)
  #:use-module (whelk modules)
  #:use-module (whelk presets)
  #:use-module (whelk state)
  #:export (xp-bar xp-preset))

(define icon-font "Font Awesome 6 Free Solid")

(define (xp-shell-menu)
  "Return a Start menu in the Windows XP order, using whelk's own actions."
  (list
   (menu-item "All Programs…" "shell:launcher")
   (menu-separator)
   (menu-item "My Computer" "xdg-open \"$HOME\"")
   (menu-item "Control Panel" "shell:settings")
   (menu-item "Search…" "shell:launcher")
   (menu-item "Run…" "shell:launcher")
   (menu-separator)
   (menu-item "About This System" "shell:about")
   (menu-separator)
   (menu-item "Lock" "shell:lock")
   (menu-item "Shut Down…" "systemctl poweroff")))

(define* (xp-bar #:rest overrides)
  "Return the XP taskbar: one bottom bar in Luna blue.

OVERRIDES are `bar' keywords -- `(xp-bar #:height 40)' is this preset's taskbar
one notch taller, and `(xp-bar #:name 'games)' is a second one beside it.  The
defaults below are what a caller does not mention."
  (apply bar
         (with-options
          (list
           #:name 'xp
           #:position 'bottom
           #:height 30
           #:margin 0
           #:exclusive? #t
           #:spacing 2
           #:padding 0
           #:font "Tahoma"
           #:font-size "9pt"
           #:icon-font icon-font

           ;; Windows XP's Luna taskbar: a strong blue surface, white labels and
           ;; square corners, with the theme's default highlight turned down.
           #:background "#245edb"
           #:foreground "#ffffff"
           #:accent "#ffd45e"
           #:border-color "#0b3fa8"
           #:radius 0
           #:opacity 1.0
           #:blur 0
           #:shine 0.35
           #:reflection 0.0
           #:flare 0.0

           ;; The task buttons are the center of the XP experience: equal
           ;; width, an icon and a pressed state for the active window, no
           ;; workspace headings (XP's taskbar has one desktop), and a click
           ;; that minimizes an already active window like the real thing.
           #:css (string-append
                  ".whelk-bar .whelk-tasks { margin: 0 2px; }\n"
                  ".whelk-bar .whelk-task {\n"
                  "  min-width: 96px;\n"
                  "  min-height: 22px;\n"
                  "  padding: 0 8px;\n"
                  "  border: 1px solid #0b3fa8;\n"
                  "  border-radius: 3px;\n"
                  "  background-image: linear-gradient(#3f8cf3, #245edb);\n"
                  "  color: #ffffff;\n"
                  "  box-shadow: inset 0 1px 0 alpha(#ffffff, 0.35);\n"
                  "}\n"
                  ".whelk-bar .whelk-task:hover {\n"
                  "  background-image: linear-gradient(#5aa0ff, #3a74e8);\n"
                  "}\n"
                  ".whelk-bar .whelk-task.active {\n"
                  "  background-image: linear-gradient(#1b4fc4, #2f6be0);\n"
                  "  border-color: #082f7a;\n"
                  "  box-shadow: inset 0 2px 3px alpha(#000000, 0.40);\n"
                  "  font-weight: 600;\n"
                  "}\n"
                  ".whelk-bar .whelk-task.untitled { font-style: italic; opacity: 0.85; }\n"
                  ".whelk-bar .whelk-task image { -gtk-icon-size: 16px; }\n")

           #:left (list (start-module #:tooltip "Start"))
           #:center (list (tasks-module #:max-length 24
                                       #:priority 20
                                       #:expand? #t
                                       #:show-workspaces? #f
                                       #:show-icons? #t))
           #:right (list (tray-module #:max-items 4 #:spacing 2)
                         (wifi-module #:format "{icon}")
                         (battery-module #:format "{icon} {capacity}%")
                         (audio-module)
                         (clock-module #:format "%H:%M"
                                       #:tooltip "{calendar}")))
          overrides)))

(define* (xp-preset #:key (name 'xp))
  "Return the Windows-XP-shaped preset: the Luna taskbar and its Start menu."
  (preset #:name name
          #:description
          "A Luna-blue bottom taskbar with Start, the focused window, the notification area and a 24-hour clock."
          #:bars (list (xp-bar #:name name))
          #:widgets '()
          #:shell-menu (xp-shell-menu)))

(register-preset! (xp-preset))
