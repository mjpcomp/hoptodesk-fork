pub const TOOLS_LIST: &str = r#"{
 "jsonrpc": "2.0",
 "result": {
  "tools": [
   {
    "name": "screenshot",
    "description": "Capture one display (or a cropped region of it) and return as a PNG image. Pick the monitor with display; x/y/width/height crop relative to that display's top-left corner — useful for inspecting toolbar buttons, dialog text, or other small UI elements.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "display": {
       "type": "integer",
       "description": "Display index in the order the client lists monitors (0 = first). Default: 0"
      },
      "x": {
       "type": "integer",
       "description": "Crop region left X coordinate in pixels"
      },
      "y": {
       "type": "integer",
       "description": "Crop region top Y coordinate in pixels"
      },
      "width": {
       "type": "integer",
       "description": "Crop region width in pixels"
      },
      "height": {
       "type": "integer",
       "description": "Crop region height in pixels"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "get_window_list",
    "description": "List all visible windows with their titles, positions, and sizes",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "mouse_click",
    "description": "Move the mouse to (x, y) and click",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "X coordinate in pixels"
      },
      "y": {
       "type": "integer",
       "description": "Y coordinate in pixels"
      },
      "button": {
       "type": "string",
       "enum": [
        "left",
        "right",
        "middle"
       ],
       "description": "Mouse button. Default: left"
      },
      "double_click": {
       "type": "boolean",
       "description": "Double-click instead of single click. Default: false"
      }
     },
     "required": [
      "x",
      "y"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "type_text",
    "description": "Type text using keyboard input. Supports unicode characters.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text to type"
      }
     },
     "required": [
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "key_press",
    "description": "Press a keyboard key or combination (e.g. 'Return', 'ctrl+a', 'alt+F4')",
    "inputSchema": {
     "type": "object",
     "properties": {
      "key": {
       "type": "string",
       "description": "Key name (e.g. 'Return', 'Escape', 'Tab', 'BackSpace', 'Delete', 'F1'-'F12', 'Up', 'Down', 'Left', 'Right', 'Home', 'End', 'PageUp', 'PageDown')"
      },
      "modifiers": {
       "type": "array",
       "items": {
        "type": "string",
        "enum": [
         "ctrl",
         "alt",
         "shift",
         "meta"
        ]
       },
       "description": "Modifier keys to hold while pressing"
      }
     },
     "required": [
      "key"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "mouse_move",
    "description": "Move the mouse to (x, y) without clicking",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "X coordinate in pixels"
      },
      "y": {
       "type": "integer",
       "description": "Y coordinate in pixels"
      }
     },
     "required": [
      "x",
      "y"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "get_device_info",
    "description": "Get this device's ID, version, platform, hostname, and signal server connection status. share_link is the link the person at this device can send to someone who will help: it opens the HopToDesk web app, and the person at this device must accept the connection. It is empty when this device does not offer it (for example Account Access Only, password-only approval, a private network or a branded app).",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "list_peers",
    "description": "List known peers (recent sessions, favorites, LAN discovered). Returns peer ID, username, hostname, platform.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "filter": {
       "type": "string",
       "enum": [
        "all",
        "recent",
        "favorites",
        "lan"
       ],
       "description": "Which peers to list. Default: all"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "connect_to_peer",
    "description": "Initiate a remote desktop connection to a peer by device ID. Spawns a new connection window. Optionally pass a password to skip the password dialog.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "The peer device ID to connect to"
      },
      "connection_type": {
       "type": "string",
       "enum": [
        "connect",
        "file-transfer",
        "port-forward"
       ],
       "description": "Type of connection. Default: connect"
      },
      "password": {
       "type": "string",
       "description": "Optional password for the remote peer. If provided, skips the password dialog."
      },
      "always_relay": {
       "type": "boolean",
       "description": "Optional. true saves 'Always connect via relay' for this peer before connecting, false clears it. Omit to keep the current setting."
      },
      "outside_eu_network": {
       "type": "boolean",
       "description": "Optional. On an account on the EU only network that allows connections outside it after a warning: true answers yes to that warning, so when the peer is not found on the EU only network this session leaves it, uses the standard HopToDesk Network and is recorded in the account audit log. Ask the human first. Refused when the account does not allow it. If a window for this peer is already open, it is only focused and this option does not reach it: close it with disconnect_peer first."
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "disconnect_peer",
    "description": "Close the remote connection to a peer by device ID",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "The peer device ID to disconnect"
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": true
    }
   },
   {
    "name": "list_active_connections",
    "description": "List all currently active remote connections with their type and alive status",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "get_ui_state",
    "description": "Get rich structured UI state for HopToDesk. Returns per-connection: toolbar buttons, connection quality (speed/fps/delay/codec), display info (resolution, current monitor), permissions (keyboard/clipboard/audio/file), dialog/popup state, Windows sessions waiting for a choice (windows_sessions), video dimensions, view settings, recording/privacy mode. No screenshot needed — use this to assess UI health programmatically.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Optional: only return UI state for this specific connection. Default: return all."
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "dismiss_dialog",
    "description": "Dismiss the currently visible modal dialog on a connection window (e.g. security code prompt, password prompt). Sends a signal to the child process via stdin pipe.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "The peer ID of the connection whose dialog to dismiss. Use 'all' to dismiss dialogs on all connections."
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "click_toolbar_button",
    "description": "Click a toolbar button or submenu item on a remote connection window. Supports top-level buttons and submenu items using 'menu:item' format. Use get_ui_state to see available buttons and submenu items. When get_ui_state lists windows_sessions, the remote PC has several Windows sessions: pick one with its button_id, for example 'windows-session:3'. When get_ui_state reports dialog_type 'windows-user' or 'windows-user-password', the remote PC asks which Windows user must approve the connection: send 'windows-user:<name>' with that user's Windows sign-in name, and that user then sees the request to accept. Returns once the window has clicked it, or an error that says why it did not, in which case nothing was clicked.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "The peer ID of the connection whose toolbar button to click."
      },
      "button_id": {
       "type": "string",
       "description": "Button ID or 'menu:item' for submenu. Top-level: fullscreen, chat, transfer-file, remote-print, recording, privacy-mode. Submenus: 'action:ctrl-alt-del', 'action:lock-screen', 'action:quick-task-manager', 'action:quick-run', 'action:quick-explorer', 'action:quick-show-desktop', 'action:restart_remote_device', 'action:take-screenshot', 'action:refresh', 'action:block-input', 'action:tunnel', 'display:original', 'display:shrink', 'display:stretch', 'display:best', 'display:balanced', 'display:low', 'display:view-only', 'display:show-remote-cursor', 'display:disable-audio', 'display:disable-clipboard', 'display:lock-after-session-end', 'keyboard:auto', 'keyboard:map', 'keyboard:translate', 'windows-session:<sid>', 'windows-user:<name>'"
      }
     },
     "required": [
      "peer_id",
      "button_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_screenshot",
    "description": "Capture the remote screen of an open session as a PNG, straight from the remote PC at its own resolution. Works while the session window is hidden or small and needs no local screen permission. Coordinates in the image are the ones session_click takes. Crop with x/y/width/height to read small text.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "display": {
       "type": "integer",
       "description": "Remote display index. Default: the display the session window shows"
      },
      "x": {
       "type": "integer",
       "description": "Crop region left X in remote pixels"
      },
      "y": {
       "type": "integer",
       "description": "Crop region top Y in remote pixels"
      },
      "width": {
       "type": "integer",
       "description": "Crop region width in remote pixels"
      },
      "height": {
       "type": "integer",
       "description": "Crop region height in remote pixels"
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "session_click",
    "description": "Click on the remote PC of an open session. x and y are remote pixels on the display, as seen in session_screenshot of that display.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "x": {
       "type": "integer",
       "description": "X in remote pixels"
      },
      "y": {
       "type": "integer",
       "description": "Y in remote pixels"
      },
      "button": {
       "type": "string",
       "enum": [
        "left",
        "right",
        "middle"
       ],
       "description": "Mouse button. Default: left"
      },
      "double": {
       "type": "boolean",
       "description": "Double-click. Default: false"
      },
      "display": {
       "type": "integer",
       "description": "Remote display index. Default: the display the session window shows"
      }
     },
     "required": [
      "peer_id",
      "x",
      "y"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_key",
    "description": "Press a key on the remote PC of an open session, with optional modifiers. The keys reach the remote PC exactly as named, whatever this computer's keyboard settings are, so ctrl is always Ctrl and win is always the Windows or Command key.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "key": {
       "type": "string",
       "description": "One character (e.g. 'v') or a key name: enter, escape, tab, backspace, delete, insert, home, end, pageup, pagedown, up, down, left, right, space, win, capslock, printscreen, f1-f12"
      },
      "modifiers": {
       "type": "array",
       "items": {
        "type": "string",
        "enum": [
         "ctrl",
         "alt",
         "shift",
         "win"
        ]
       },
       "description": "Modifier keys held during the press"
      }
     },
     "required": [
      "peer_id",
      "key"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_type",
    "description": "Type text on the remote PC of an open session, into whatever has focus there, at about 30 characters a second. The text arrives as text, so any characters work. At most 500 characters; for longer text use session_clipboard and paste. Does not press Enter; use session_key for that.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "text": {
       "type": "string",
       "description": "Text to type"
      }
     },
     "required": [
      "peer_id",
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_clipboard",
    "description": "Put text on the clipboard of the remote PC of an open session, ready to paste there with session_key ctrl+v.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "text": {
       "type": "string",
       "description": "Text for the remote clipboard"
      }
     },
     "required": [
      "peer_id",
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_resolution",
    "description": "Read or change the screen resolution of the remote PC of an open session. Without width and height it returns the current resolution of the display the session shows and the resolutions that display offers. With width and height it switches that display to one of the offered resolutions. The remote PC goes back to its own resolution when the session ends, and later connections from this PC to that peer ask for the same resolution again.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "width": {
       "type": "integer",
       "description": "New width in pixels, one of the offered resolutions. Leave out to read"
      },
      "height": {
       "type": "integer",
       "description": "New height in pixels, one of the offered resolutions. Leave out to read"
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_virtual_display",
    "description": "Read or switch the virtual display of the remote PC of an open session. Without on it returns whether the remote PC offers a virtual display and whether it is on. With on true the remote PC adds a second screen that the session can show; with on false it removes it. The virtual display goes away when the session ends, and later connections from this PC to that peer turn it on again until it is switched off.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "on": {
       "type": "boolean",
       "description": "true adds the virtual display, false removes it. Leave out to read"
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "session_usb_devices",
    "description": "List, share or stop sharing the USB devices plugged into this PC, in an open session with a Windows PC. Without action, or with action list, it returns the USB devices on this PC: instance, name, vendor, product, refusal (why a device cannot be shared), id and shared. With action share and device, the device leaves this PC and appears on the remote PC until it is stopped or the session ends. With action stop and id, it comes back to this PC. This PC must run Windows or Linux, and the remote PC must run Windows and allow USB devices. A keyboard, mouse or other input device also needs keyboard control in the session, a storage device needs File Transfer, and a network adapter needs TCP Tunneling.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID of the open session"
      },
      "action": {
       "type": "string",
       "enum": [
        "list",
        "share",
        "stop"
       ],
       "description": "list (the default), share or stop"
      },
      "device": {
       "type": "string",
       "description": "For share: the instance value of a device from list"
      },
      "id": {
       "type": "integer",
       "description": "For stop: the id value of a shared device from list"
      }
     },
     "required": [
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "transfer_file",
    "description": "Transfer one file or folder over an open file-transfer window. Open the window first with connect_to_peer using connection_type 'file-transfer'. Use direction 'download' to pull from the remote machine, 'upload' to push from this machine. Returns once the transfer window has started the job, or an error when it did not, in which case nothing was sent. Poll get_ui_state or the transfer window for progress.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID with an open file-transfer window."
      },
      "direction": {
       "type": "string",
       "enum": [
        "download",
        "upload"
       ],
       "description": "download pulls from the remote machine, upload pushes from this one. Defaults to download."
      },
      "path": {
       "type": "string",
       "description": "Full source path of the file or folder."
      },
      "to": {
       "type": "string",
       "description": "Full destination path, including the file or folder name."
      }
     },
     "required": [
      "peer_id",
      "path",
      "to"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "open_tunnel",
    "description": "Add a TCP tunnel on an open port-forward window, forwarding a local port to a host and port reachable from the remote machine. Open the window first with connect_to_peer using connection_type 'port-forward'. Returns once the local port is listening, or an error when it is not, in which case no tunnel was added. Connections through the tunnel fail if the remote machine's policy or settings disable tunneling.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "Peer ID with an open port-forward window."
      },
      "local_port": {
       "type": "integer",
       "description": "Port to listen on locally, 1 to 65535."
      },
      "remote_host": {
       "type": "string",
       "description": "Host to reach from the remote machine. Defaults to localhost."
      },
      "remote_port": {
       "type": "integer",
       "description": "Port on the remote host, 1 to 65535."
      }
     },
     "required": [
      "peer_id",
      "local_port",
      "remote_port"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "test_print",
    "description": "Send a test print job to the configured remote printer. This simulates receiving a print job from the remote machine — useful for verifying the local print pipeline works. Requires set_remote_printer to be configured first.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text content to print. Default: 'HopToDesk Remote Print Test'"
      }
     }
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "set_remote_printer",
    "description": "Set the printer for remote print jobs and enable auto-print mode. When enabled, print jobs from the remote machine are automatically sent to the selected printer without showing a dialog. Use 'auto' for printer_name to auto-select the only available printer. Returns the list of available printers if no name is given.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "printer_name": {
       "type": "string",
       "description": "Printer name to use, or 'auto' to select the only available printer. Omit to list available printers."
      },
      "auto_print": {
       "type": "boolean",
       "description": "Enable auto-print mode (default: true). When true, incoming print jobs are sent directly to the printer without prompting."
      }
     }
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "export_settings",
    "description": "Return this computer's HopToDesk settings as a settings file (JSON). Apply it to other computers with import_settings or the --import-settings command line option. The file holds only the shareable settings: never the device ID, keys, passwords, server addresses or dashboard link.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Optional full path. When given, the settings file is also saved there."
      }
     }
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "import_settings",
    "description": "Apply a HopToDesk settings file to this computer, the same as the --import-settings command line option. Needs the installed app and administrator rights (root on macOS and Linux). Settings that a dashboard device policy sets, or that the app's build locks, are kept. Settings that are not allowed in a settings file are skipped. Returns which settings were applied and which were skipped.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Full path of a settings file made by export_settings or the Export Settings button."
      },
      "settings": {
       "type": "object",
       "description": "The settings file content, or only its settings object, for example {\"enable-file-transfer\": false}."
      }
     }
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": true,
     "confirmationHint": true
    }
   },
   {
    "name": "export_connections",
    "description": "Return this computer's saved connections (recent sessions and favorites) as a connections file (JSON): ID, name, user, computer name, platform and favorite mark. It never holds saved passwords. Saved passwords leave a computer only when a person exports with a file password through Export Connections in the app's Settings.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Optional full path. When given, the connections file is also saved there."
      }
     }
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "import_connections",
    "description": "Add the connections in a connections file to this computer's saved connections, the same as Import Connections in the app's Settings. A connection already on this computer keeps its name and saved password; only missing details are filled in. Saved passwords in the file are not imported by this tool: a person imports them in the app with the file password. Returns how many connections were added, updated, unchanged and skipped.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Full path of a connections file made by export_connections or the Export Connections button."
      },
      "connections": {
       "type": "object",
       "description": "The connections file content, as returned by export_connections."
      }
     }
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": false,
     "confirmationHint": true
    }
   },
   {
    "name": "wait_for_event",
    "description": "Block until a specified event occurs or timeout. Eliminates polling — use this instead of looping get_ui_state. Events: 'connection_ready' (peer connects and video starts; status 'no_picture' with a hint when the remote device logs in but sends no picture), 'connection_closed' (peer disconnects), 'dialog_appeared' (dialog/prompt shows up), 'dialog_dismissed' (dialog closes), 'quality_stable' (fps > 0 and delay < 500ms). Returns the current state when the event fires.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "event": {
       "type": "string",
       "enum": [
        "connection_ready",
        "connection_closed",
        "dialog_appeared",
        "dialog_dismissed",
        "quality_stable"
       ],
       "description": "The event to wait for"
      },
      "peer_id": {
       "type": "string",
       "description": "Peer ID to monitor. Required for connection_ready, connection_closed, dialog_appeared, dialog_dismissed, quality_stable."
      },
      "timeout_ms": {
       "type": "integer",
       "description": "Maximum time to wait in milliseconds. Default: 30000 (30s). Max: 60000 (60s)."
      }
     },
     "required": [
      "event",
      "peer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "exec_operation",
    "description": "Execute a predefined system operation on this device. Operations are hardcoded — only the operation name is accepted, no raw shell commands. Device must be enrolled with a dashboard.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "operation": {
       "type": "string",
       "enum": [
        "get_system_info",
        "disk_usage",
        "list_processes",
        "network_info",
        "get_service_logs",
        "ping_test",
        "installed_software",
        "get_security_posture",
        "restart_hoptodesk",
        "kill_process",
        "flush_dns",
        "reboot_device",
        "shutdown_device",
        "clear_temp_files",
        "run_update_check",
        "update_client",
        "list_services",
        "get_event_logs",
        "restart_service",
        "get_connection_history",
        "send_logs"
       ],
       "description": "The operation to execute. get_connection_history lists every incoming session to this device (who, when, how long, how it was approved and what it could do) and recent dropped sessions with which side lost its connection and how long it took to come back. send_logs sends this device's recent logs, with names, keys, emails and the last part of each IP address removed, to HopToDesk support and returns a code for the support ticket."
      },
      "sort_by": {
       "type": "string",
       "enum": [
        "cpu",
        "memory"
       ],
       "description": "For list_processes: sort by cpu or memory"
      },
      "limit": {
       "type": "integer",
       "description": "For list_processes: max number of processes"
      },
      "lines": {
       "type": "integer",
       "description": "For get_service_logs: number of log lines (max 200)"
      },
      "days": {
       "type": "integer",
       "description": "For get_connection_history: how many days back, 1 to 31 (default 7)"
      },
      "host": {
       "type": "string",
       "description": "For ping_test: hostname or IP to ping"
      },
      "count": {
       "type": "integer",
       "description": "For ping_test: number of pings (max 10). For get_event_logs: number of events (max 200)"
      },
      "log": {
       "type": "string",
       "enum": [
        "System",
        "Application"
       ],
       "description": "For get_event_logs: which log to read"
      },
      "level": {
       "type": "string",
       "enum": [
        "error",
        "warning",
        "all"
       ],
       "description": "For get_event_logs: error, warning and worse, or all events"
      },
      "process_name": {
       "type": "string",
       "description": "For kill_process: name of process to kill"
      },
      "pid": {
       "type": "integer",
       "description": "For kill_process: PID to kill"
      }
     },
     "required": [
      "operation"
     ]
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": true,
     "confirmationHint": true
    }
   },
   {
    "name": "get_clipboard",
    "description": "Read the current text content of the local clipboard",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "set_clipboard",
    "description": "Set the local clipboard to the specified text content",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text to copy to the clipboard"
      }
     },
     "required": [
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "send_chat_message",
    "description": "Send a chat message to a connected remote peer. Requires a remote desktop window for the peer, opened with connect_to_peer using connection_type 'connect'. Returns once the window has sent the message, or an error when it did not, in which case nothing was sent.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "peer_id": {
       "type": "string",
       "description": "The peer ID of the active connection to send the message to"
      },
      "text": {
       "type": "string",
       "description": "The chat message text to send"
      }
     },
     "required": [
      "peer_id",
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "switch_permission",
    "description": "Toggle a permission on an incoming remote connection. Only works for connections where a remote peer is connected TO this device (not outgoing connections you initiated). Permissions: keyboard, clipboard, audio, file, restart, recording.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "conn_id": {
       "type": "integer",
       "description": "The incoming connection ID (from list_incoming_connections)"
      },
      "permission": {
       "type": "string",
       "enum": [
        "keyboard",
        "clipboard",
        "audio",
        "file",
        "restart",
        "recording"
       ],
       "description": "The permission to toggle"
      },
      "enabled": {
       "type": "boolean",
       "description": "true to enable, false to disable"
      }
     },
     "required": [
      "conn_id",
      "permission",
      "enabled"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "list_incoming_connections",
    "description": "List all incoming remote connections (peers connected TO this device). Returns connection ID, peer info, authorization status, and permissions. Use conn_id with switch_permission to manage permissions.",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "list_local_files",
    "description": "List files and directories at a given path on this device. Returns name, size, type (file/directory), and modified timestamp.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Directory path to list. Default: home directory"
      },
      "include_hidden": {
       "type": "boolean",
       "description": "Include hidden files (starting with '.'). Default: false"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "read_local_file",
    "description": "Read the text content of a local file. For binary files, returns base64-encoded content. Max 1MB.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Absolute path to the file to read"
      }
     },
     "required": [
      "path"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "upload_file_to_url",
    "description": "Upload a local file to a dashboard-issued https URL (used by the dashboard's pull_file_from_device flow). Returns immediately with a transfer id; the upload runs in the background. Poll get_file_transfer_status with the transfer_id.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "path": {
       "type": "string",
       "description": "Absolute path of the local file to upload"
      },
      "url": {
       "type": "string",
       "description": "The https destination URL to PUT the file to"
      },
      "transfer_id": {
       "type": "string",
       "description": "Transfer id to track this upload under"
      },
      "max_bytes": {
       "type": "integer",
       "description": "Reject files larger than this many bytes"
      }
     },
     "required": [
      "path",
      "url",
      "transfer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "download_file_from_url",
    "description": "Download a file from an https URL to a local path (used by the dashboard's push_file_to_device flow). Returns immediately with a transfer id; the download runs in the background. Poll get_file_transfer_status with the transfer_id.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "url": {
       "type": "string",
       "description": "The https URL to download from"
      },
      "to": {
       "type": "string",
       "description": "Absolute destination path on this device, including the file name"
      },
      "transfer_id": {
       "type": "string",
       "description": "Transfer id to track this download under"
      },
      "overwrite": {
       "type": "boolean",
       "description": "Overwrite an existing destination file. Default false"
      },
      "max_bytes": {
       "type": "integer",
       "description": "Reject downloads larger than this many bytes"
      }
     },
     "required": [
      "url",
      "to",
      "transfer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": true
    }
   },
   {
    "name": "get_file_transfer_status",
    "description": "Get the status of an upload_file_to_url or download_file_from_url transfer by its transfer_id. Returns status (pending, complete, or failed), bytes transferred, and any error.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "transfer_id": {
       "type": "string",
       "description": "The transfer id returned by the transfer tool"
      }
     },
     "required": [
      "transfer_id"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "run_command",
    "description": "Execute a shell command on this device. Runs via cmd.exe on Windows or /bin/sh on Unix. Device must be enrolled with a dashboard. Output is truncated to 64KB.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "command": {
       "type": "string",
       "description": "The shell command to execute"
      },
      "timeout": {
       "type": "integer",
       "description": "Timeout in seconds (default: 30, max: 120)"
      }
     },
     "required": [
      "command"
     ]
    },
    "annotations": {
     "readOnlyHint": false,
     "destructiveHint": true,
     "confirmationHint": true
    }
   },
   {
    "name": "scroll",
    "description": "Scroll the mouse wheel at a position. Move the mouse to (x, y) first if provided, then scroll in the given direction.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "X coordinate to scroll at. Omit to scroll at current position."
      },
      "y": {
       "type": "integer",
       "description": "Y coordinate to scroll at. Omit to scroll at current position."
      },
      "direction": {
       "type": "string",
       "enum": [
        "up",
        "down",
        "left",
        "right"
       ],
       "description": "Scroll direction. Default: down"
      },
      "amount": {
       "type": "integer",
       "description": "Number of scroll lines. Default: 3"
      }
     }
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "mouse_drag",
    "description": "Click and drag from one point to another. Useful for selecting text, moving windows, resizing, or drag-and-drop operations.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "start_x": {
       "type": "integer",
       "description": "Start X coordinate"
      },
      "start_y": {
       "type": "integer",
       "description": "Start Y coordinate"
      },
      "end_x": {
       "type": "integer",
       "description": "End X coordinate"
      },
      "end_y": {
       "type": "integer",
       "description": "End Y coordinate"
      },
      "button": {
       "type": "string",
       "enum": [
        "left",
        "right",
        "middle"
       ],
       "description": "Mouse button. Default: left"
      },
      "steps": {
       "type": "integer",
       "description": "Number of intermediate move steps for smooth drag. Default: 10"
      }
     },
     "required": [
      "start_x",
      "start_y",
      "end_x",
      "end_y"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "wait_for_screen_change",
    "description": "Block until pixels change on the screen (or in a region). Use after performing an action to wait for the UI to update instead of polling with screenshots. Returns when the screen changes or timeout is reached.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "Region left X coordinate"
      },
      "y": {
       "type": "integer",
       "description": "Region top Y coordinate"
      },
      "width": {
       "type": "integer",
       "description": "Region width"
      },
      "height": {
       "type": "integer",
       "description": "Region height"
      },
      "timeout_ms": {
       "type": "integer",
       "description": "Max wait time in milliseconds. Default: 10000. Max: 60000."
      },
      "threshold": {
       "type": "number",
       "description": "Percentage of pixels that must change to trigger. Default: 1.0"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "screen_diff_summary",
    "description": "Two-phase screen comparison. Call once with no reference_id to capture a baseline (returns a reference_id). Then perform your action. Then call again with the reference_id to compare — returns which grid sectors changed and by how much. References expire after 60 seconds.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "reference_id": {
       "type": "string",
       "description": "Reference ID from a previous baseline capture. Omit to capture a new baseline."
      },
      "x": {
       "type": "integer",
       "description": "Region left X coordinate"
      },
      "y": {
       "type": "integer",
       "description": "Region top Y coordinate"
      },
      "width": {
       "type": "integer",
       "description": "Region width"
      },
      "height": {
       "type": "integer",
       "description": "Region height"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "verify_action_result",
    "description": "Verify that a screen action had an effect. Captures the current screen, then polls for pixel changes. Returns whether the screen changed and which regions were affected. Use immediately after clicking a button or performing an action.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "Region left X coordinate"
      },
      "y": {
       "type": "integer",
       "description": "Region top Y coordinate"
      },
      "width": {
       "type": "integer",
       "description": "Region width"
      },
      "height": {
       "type": "integer",
       "description": "Region height"
      },
      "timeout_ms": {
       "type": "integer",
       "description": "Max wait time in milliseconds. Default: 3000. Max: 30000."
      },
      "threshold": {
       "type": "number",
       "description": "Percentage of pixels that must change. Default: 1.0"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "start_recording",
    "description": "Start recording MCP tool calls into a workflow. All subsequent tool calls (except recording tools) will be captured with their arguments and relative timestamps. Call stop_recording to get the recorded workflow.",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "stop_recording",
    "description": "Stop recording and return the captured workflow as a JSON array of steps. Each step has tool_name, arguments, and delay_ms (time since previous step). The returned workflow can be passed to replay_workflow.",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "replay_workflow",
    "description": "Replay a previously recorded workflow. Executes each step in sequence with the recorded delays. Use delay_multiplier to speed up (0.5) or slow down (2.0) playback. A replay takes at most 50 steps. Each delay is capped at 10 seconds, and all delays together at 25 seconds.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "steps": {
       "type": "array",
       "description": "Array of workflow steps from stop_recording. Each: {tool_name, arguments, delay_ms}",
       "items": {
        "type": "object",
        "properties": {
         "tool_name": {
          "type": "string"
         },
         "arguments": {
          "type": "object"
         },
         "delay_ms": {
          "type": "integer"
         }
        },
        "required": [
         "tool_name",
         "arguments"
        ]
       }
      },
      "delay_multiplier": {
       "type": "number",
       "description": "Multiply all delays by this factor. Default: 1.0. Use 0 for no delays."
      }
     },
     "required": [
      "steps"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "read_screen_text",
    "description": "OCR the primary display (or a cropped region) and return recognized text. Uses native OS OCR (Windows Media.Ocr / macOS Vision framework). Useful for reading dialog text, error messages, labels, or any on-screen text.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "x": {
       "type": "integer",
       "description": "Crop region left X coordinate in pixels"
      },
      "y": {
       "type": "integer",
       "description": "Crop region top Y coordinate in pixels"
      },
      "width": {
       "type": "integer",
       "description": "Crop region width in pixels"
      },
      "height": {
       "type": "integer",
       "description": "Crop region height in pixels"
      },
      "language": {
       "type": "string",
       "description": "BCP-47 language tag (e.g. 'en', 'ja'). Default: system default"
      }
     }
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "get_screen_size",
    "description": "Get the primary display resolution in pixels. Returns width and height.",
    "inputSchema": {
     "type": "object",
     "properties": {}
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "find_element",
    "description": "OCR the screen and find text matching a query. Returns matching text blocks with their pixel coordinates and center points, useful for clicking. Case-insensitive substring match by default.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text to search for on screen"
      },
      "exact": {
       "type": "boolean",
       "description": "Require exact match instead of substring. Default: false"
      }
     },
     "required": [
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "click_text",
    "description": "OCR the screen, find the specified text, and click its center in one step. Reduces 3 round-trips (screenshot + find + click) to 1.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text to find and click"
      },
      "button": {
       "type": "string",
       "enum": [
        "left",
        "right",
        "middle"
       ],
       "description": "Mouse button. Default: left"
      },
      "occurrence": {
       "type": "integer",
       "description": "Which occurrence to click if text appears multiple times (1-based). Default: 1"
      }
     },
     "required": [
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "wait_for_text",
    "description": "Block until specific text appears on screen via OCR polling. Returns when text is found or timeout is reached.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "text": {
       "type": "string",
       "description": "Text to wait for (case-insensitive substring match)"
      },
      "timeout_ms": {
       "type": "integer",
       "description": "Maximum wait time in ms. Default: 10000, max: 60000"
      },
      "interval_ms": {
       "type": "integer",
       "description": "Polling interval in ms. Default: 500"
      }
     },
     "required": [
      "text"
     ]
    },
    "annotations": {
     "readOnlyHint": true
    }
   },
   {
    "name": "key_hold",
    "description": "Press and hold a key without releasing it. Use with key_release for modifier+click workflows (e.g. Ctrl+click, Shift+drag).",
    "inputSchema": {
     "type": "object",
     "properties": {
      "key": {
       "type": "string",
       "description": "Key to hold (e.g. 'ctrl', 'shift', 'alt', 'meta', or any key name from key_press)"
      }
     },
     "required": [
      "key"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   },
   {
    "name": "key_release",
    "description": "Release a previously held key. Must be paired with a prior key_hold call.",
    "inputSchema": {
     "type": "object",
     "properties": {
      "key": {
       "type": "string",
       "description": "Key to release (must match a prior key_hold)"
      }
     },
     "required": [
      "key"
     ]
    },
    "annotations": {
     "readOnlyHint": false
    }
   }
  ]
 }
}"#;

#[cfg(test)]
mod tests {
    #[test]
    fn the_tool_list_parses_and_every_tool_has_a_name_and_a_schema() {
        let list: serde_json::Value = serde_json::from_str(super::TOOLS_LIST).unwrap();
        assert_eq!(list["jsonrpc"], "2.0");
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 57);
        for tool in tools {
            assert!(tool["name"].as_str().map_or(false, |name| !name.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
        }
    }
}
