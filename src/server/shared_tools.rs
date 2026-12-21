use super::user_link;
use crate::{
    ipc::{self, Data, DataSessionAgent},
    settings_file,
    shared_mac::{self, LinkKind},
};
use hbb_common::{
    config::Config,
    log,
    tokio::{self, sync::oneshot, time::timeout},
};
use serde_json::Value;
use std::time::Duration;

const MAX_TOOL_CALLS: usize = 4;
const TOOL_LINKS_READY: usize = 2;
const ANSWER_SLACK_SECS: u64 = 30;
const LONGEST_COMMAND_SECS: u64 = 120;
const LONGEST_SCRIPT_SECS: u64 = 1805;
const LONGEST_OTHER_SECS: u64 = 300;
const MAX_ERROR_CHARS: usize = 4096;

pub const NO_SCREEN: &str = "The screen of this Mac is not ready, try again in a few seconds";
const TOOL_STOPPED: &str = "The tool stopped before it answered";
const ROOT_OPENS_NO_PATH: &str = "On a Mac that shares one ID, settings come and go as text only, not as a file path";
const NO_SETTINGS: &str = "Give a settings object.";

#[derive(PartialEq, Debug)]
enum Place {
    Root,
    Console,
    Nowhere,
}

fn place_of(tool: &str, arguments: &Value) -> Place {
    match tool {
        "get_device_info" | "get_device_health" | "start_recording" | "stop_recording" | "replay_workflow"
        | "list_incoming_connections" | "switch_permission" | "export_settings" | "import_settings" => Place::Root,
        "exec_operation" => place_of_operation(arguments["operation"].as_str().unwrap_or_default()),
        "screenshot" | "screen_preview" | "get_window_list" | "mouse_click" | "type_text" | "key_press"
        | "mouse_move" | "scroll" | "mouse_drag" | "key_hold" | "key_release" | "wait_for_screen_change"
        | "screen_diff_summary" | "verify_action_result" | "read_screen_text" | "get_screen_size"
        | "find_element" | "click_text" | "wait_for_text" | "get_clipboard" | "set_clipboard" | "run_command"
        | "list_local_files" | "read_local_file" | "upload_file_to_url" | "download_file_from_url"
        | "get_file_transfer_status" | "list_peers" | "connect_to_peer" | "disconnect_peer"
        | "list_active_connections" | "get_ui_state" | "dismiss_dialog" | "click_toolbar_button"
        | "session_screenshot" | "session_click" | "session_key" | "session_type" | "session_clipboard"
        | "session_resolution" | "session_virtual_display" | "transfer_file" | "open_tunnel"
        | "send_chat_message" | "wait_for_event" | "set_remote_printer" | "test_print" | "export_connections"
        | "import_connections" => Place::Console,
        _ => Place::Nowhere,
    }
}

fn place_of_operation(operation: &str) -> Place {
    match operation {
        "restart_hoptodesk" | "send_logs" | "update_client" | "get_service_logs" | "get_connection_history" => {
            Place::Root
        }
        "get_system_info" | "disk_usage" | "list_processes" | "network_info" | "ping_test" | "installed_software"
        | "get_security_posture" | "kill_process" | "flush_dns" | "reboot_device" | "shutdown_device"
        | "clear_temp_files" | "run_update_check" | "list_services" | "get_event_logs" | "restart_service"
        | "run_script" => Place::Console,
        _ => Place::Nowhere,
    }
}

pub fn run(tool: &str, arguments: &Value) -> Result<Value, String> {
    match place_of(tool, arguments) {
        Place::Root => run_as_root(tool, arguments),
        Place::Console => {
            if tool == "screen_preview" && crate::server::Connection::click_approval_required() {
                return Err(crate::mcp_server::PREVIEW_NEEDS_APPROVAL.to_owned());
            }
            ask_the_console(tool, arguments)
        }
        Place::Nowhere if tool == "exec_operation" => {
            Err(format!("Unknown operation: {}", arguments["operation"].as_str().unwrap_or_default()))
        }
        Place::Nowhere => Err(format!("Unknown tool: {}", tool)),
    }
}

fn run_as_root(tool: &str, arguments: &Value) -> Result<Value, String> {
    let names_a_path = arguments["path"].as_str().map_or(false, |path| !path.trim().is_empty());
    match tool {
        "export_settings" | "import_settings" if names_a_path => Err(ROOT_OPENS_NO_PATH.to_owned()),
        "export_settings" => Ok(as_text(settings_file::export_json(&Config::get_options()))),
        "import_settings" => import_into_root(arguments),
        _ => crate::mcp_server::run_tool(tool, arguments),
    }
}

fn import_into_root(arguments: &Value) -> Result<Value, String> {
    if !arguments["settings"].is_object() {
        return Err(NO_SETTINGS.to_owned());
    }
    let text = settings_file::file_text_from_value(&arguments["settings"]);
    let parsed = settings_file::parse(&text)?;
    if parsed.values.is_empty() && parsed.skipped.is_empty() {
        return Err(NO_SETTINGS.to_owned());
    }
    crate::device_link::refresh_settings();
    let report = settings_file::apply_in_service(&text);
    Ok(as_text(settings_file::report_to_json(&report)))
}

fn as_text(text: String) -> Value {
    serde_json::json!([{ "type": "text", "text": text }])
}

fn answer_limit(tool: &str, arguments: &Value) -> Duration {
    let secs = match tool {
        "run_command" => LONGEST_COMMAND_SECS,
        "exec_operation" if arguments["operation"] == "run_script" => LONGEST_SCRIPT_SECS,
        _ => LONGEST_OTHER_SECS,
    };
    Duration::from_secs(secs + ANSWER_SLACK_SECS)
}

fn ask_the_console(tool: &str, arguments: &Value) -> Result<Value, String> {
    let runtime = shared_mac::host_runtime().ok_or_else(|| NO_SCREEN.to_owned())?;
    let call = Data::SessionAgent(DataSessionAgent::Tool { name: tool.to_owned(), arguments: arguments.to_string() });
    let limit = answer_limit(tool, arguments);
    let tool = tool.to_owned();
    let ask = move || runtime.block_on(ask(call, limit, tool));
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::thread::spawn(ask).join().unwrap_or_else(|_| Err(TOOL_STOPPED.to_owned()));
    }
    ask()
}

fn started(answer: &Data) -> bool {
    matches!(answer, Data::SessionAgent(DataSessionAgent::ToolStarted))
}

async fn ask(call: Data, limit: Duration, tool: String) -> Result<Value, String> {
    let (uid, mut conn) = user_link::claim(0, LinkKind::Tools, call, started).await.map_err(|_| NO_SCREEN.to_owned())?;
    log::info!("The {} tool runs as user {}", tool, uid);
    match timeout(limit, conn.next()).await {
        Ok(Ok(Some(Data::SessionAgent(DataSessionAgent::ToolAnswer { content: Some(content), .. })))) => {
            serde_json::from_str(&content).map_err(|_| TOOL_STOPPED.to_owned())
        }
        Ok(Ok(Some(Data::SessionAgent(DataSessionAgent::ToolAnswer { error: Some(error), .. })))) => {
            Err(error.chars().take(MAX_ERROR_CHARS).collect())
        }
        Err(_) => Err(format!("The {} tool did not answer in {} seconds", tool, limit.as_secs())),
        _ => Err(TOOL_STOPPED.to_owned()),
    }
}

pub fn start_user_side(uid: u32) {
    std::thread::spawn(move || {
        user_link::run_user_side(
            uid,
            "AI tools",
            1,
            user_link::offer(
                uid,
                "an AI tool",
                |sid| Data::SessionAgent(DataSessionAgent::ToolsHello { sid }),
                |asked| match asked {
                    Data::SessionAgent(DataSessionAgent::Tool { name, arguments }) => Some((0, (name, arguments))),
                    _ => None,
                },
                Some(|| Data::SessionAgent(DataSessionAgent::ToolStarted)),
                MAX_TOOL_CALLS,
                TOOL_LINKS_READY,
                |conn, _, call: (String, String)| answer(conn, call),
            ),
        )
    });
}

async fn answer(mut conn: ipc::CaptureHost, (tool, arguments): (String, String)) {
    let (done, result) = oneshot::channel();
    let name = tool.clone();
    std::thread::spawn(move || {
        let arguments = serde_json::from_str(&arguments).unwrap_or(Value::Null);
        done.send(crate::mcp_server::run_tool(&name, &arguments)).ok();
    });
    let (content, error) = match result.await {
        Ok(Ok(content)) => (Some(content.to_string()), None),
        Ok(Err(error)) => (None, Some(error)),
        Err(_) => (None, Some(TOOL_STOPPED.to_owned())),
    };
    if conn.send(&Data::SessionAgent(DataSessionAgent::ToolAnswer { content, error })).await.is_err() {
        log::warn!("The answer of the {} tool did not reach the root service", tool);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_listed_tool_has_a_place() {
        let list: Value = serde_json::from_str(crate::mcp_tools::TOOLS_LIST).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.len() > 50);
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let operations = tool["inputSchema"]["properties"]["operation"]["enum"].as_array().cloned().unwrap_or_default();
            if name == "exec_operation" {
                assert!(operations.len() > 15);
            }
            for operation in operations {
                let arguments = json!({ "operation": operation });
                assert_ne!(place_of(name, &arguments), Place::Nowhere, "{} has no place on a shared Mac", operation);
            }
            if name != "exec_operation" {
                assert_ne!(place_of(name, &json!({})), Place::Nowhere, "{} has no place on a shared Mac", name);
            }
        }
    }

    #[test]
    fn screen_and_commands_run_as_the_person_at_the_screen() {
        for tool in ["screenshot", "type_text", "get_clipboard", "run_command", "read_local_file", "connect_to_peer"] {
            assert_eq!(place_of(tool, &json!({})), Place::Console, "{}", tool);
        }
        for operation in ["run_script", "list_processes", "reboot_device", "kill_process"] {
            assert_eq!(place_of("exec_operation", &json!({ "operation": operation })), Place::Console, "{}", operation);
        }
    }

    #[test]
    fn the_device_itself_answers_as_root() {
        for tool in ["get_device_info", "replay_workflow", "start_recording", "import_settings"] {
            assert_eq!(place_of(tool, &json!({})), Place::Root, "{}", tool);
        }
        for operation in ["send_logs", "update_client", "restart_hoptodesk", "get_connection_history"] {
            assert_eq!(place_of("exec_operation", &json!({ "operation": operation })), Place::Root, "{}", operation);
        }
    }

    #[test]
    fn unknown_tools_and_operations_run_nowhere() {
        assert_eq!(place_of("android_tap", &json!({})), Place::Nowhere);
        assert_eq!(place_of("made_up", &json!({})), Place::Nowhere);
        assert_eq!(place_of("exec_operation", &json!({ "operation": "made_up" })), Place::Nowhere);
        assert_eq!(place_of("exec_operation", &json!({})), Place::Nowhere);
    }

    #[test]
    fn root_never_opens_a_settings_path() {
        for tool in ["export_settings", "import_settings"] {
            assert_eq!(run_as_root(tool, &json!({ "path": "/etc/hosts" })).unwrap_err(), ROOT_OPENS_NO_PATH);
        }
    }

    #[test]
    fn root_imports_only_a_settings_object() {
        assert_eq!(run_as_root("import_settings", &json!({})).unwrap_err(), NO_SETTINGS);
        assert_eq!(run_as_root("import_settings", &json!({ "settings": {} })).unwrap_err(), NO_SETTINGS);
    }

    #[test]
    fn scripts_may_run_longer_than_commands() {
        assert!(answer_limit("exec_operation", &json!({ "operation": "run_script" })) > Duration::from_secs(1800));
        assert!(answer_limit("run_command", &json!({})) > Duration::from_secs(120));
        assert!(answer_limit("screenshot", &json!({})) < Duration::from_secs(600));
    }
}
