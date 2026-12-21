use hbb_common::serde_json::Value;

pub const ASK_SECONDS: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionRights {
    pub keyboard: bool,
    pub clipboard: bool,
    pub file_transfer: bool,
    pub terminal: bool,
    pub audio: bool,
    pub printing: bool,
    pub tunnel: bool,
    pub camera: bool,
    pub restart: bool,
    pub block_input: bool,
    pub recording: bool,
    pub switch_sides: bool,
    pub kvm: bool,
    pub usb: bool,
    pub ask_first: bool,
    pub connect_when_nobody: bool,
}

impl SessionRights {
    pub fn parse(value: &Value) -> Option<Self> {
        if value.is_null() {
            return None;
        }
        let rights = &value["rights"];
        let on = |key: &str| rights[key].as_bool() == Some(true);
        let ask_first = value["ask_first"].as_bool() != Some(false);
        Some(Self {
            keyboard: on("keyboard"),
            clipboard: on("clipboard"),
            file_transfer: on("file_transfer"),
            terminal: on("terminal"),
            audio: on("audio"),
            printing: on("printing"),
            tunnel: on("tunnel"),
            camera: on("camera"),
            restart: on("restart"),
            block_input: on("block_input"),
            recording: on("recording"),
            switch_sides: on("switch_sides"),
            kvm: on("kvm"),
            usb: on("usb"),
            ask_first,
            connect_when_nobody: ask_first && value["when_no_user"].as_str() == Some("connect"),
        })
    }

    pub fn parse_stored(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        Some(
            hbb_common::serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|v| Self::parse(&v))
                .unwrap_or_else(Self::nothing),
        )
    }

    pub fn nothing() -> Self {
        Self {
            keyboard: false,
            clipboard: false,
            file_transfer: false,
            terminal: false,
            audio: false,
            printing: false,
            tunnel: false,
            camera: false,
            restart: false,
            block_input: false,
            recording: false,
            switch_sides: false,
            kvm: false,
            usb: false,
            ask_first: true,
            connect_when_nobody: false,
        }
    }

    pub fn and(self, other: Self) -> Self {
        Self {
            keyboard: self.keyboard && other.keyboard,
            clipboard: self.clipboard && other.clipboard,
            file_transfer: self.file_transfer && other.file_transfer,
            terminal: self.terminal && other.terminal,
            audio: self.audio && other.audio,
            printing: self.printing && other.printing,
            tunnel: self.tunnel && other.tunnel,
            camera: self.camera && other.camera,
            restart: self.restart && other.restart,
            block_input: self.block_input && other.block_input,
            recording: self.recording && other.recording,
            switch_sides: self.switch_sides && other.switch_sides,
            kvm: self.kvm && other.kvm,
            usb: self.usb && other.usb,
            ask_first: self.ask_first || other.ask_first,
            connect_when_nobody: self.connect_when_nobody && other.connect_when_nobody,
        }
    }

    pub fn narrowed_by(current: Option<Self>, update: Option<Self>) -> Option<Self> {
        match (current, update) {
            (Some(a), Some(b)) => Some(a.and(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn allows_permission(&self, name: &str) -> bool {
        match name {
            "keyboard" => self.keyboard,
            "clipboard" => self.clipboard,
            "audio" => self.audio,
            "file" => self.file_transfer,
            "restart" => self.restart,
            "recording" => self.recording,
            "block_input" => self.block_input,
            "camera" => self.camera,
            "terminal" => self.terminal,
            "tunnel" => self.tunnel,
            "printing" => self.printing,
            "switch_sides" => self.switch_sides,
            "kvm" => self.kvm,
            "usb" => self.usb,
            _ => true,
        }
    }

    pub fn taken_away(&self) -> Vec<String> {
        [
            "keyboard", "clipboard", "audio", "file", "restart", "recording", "block_input", "camera",
            "terminal", "tunnel", "printing", "switch_sides", "kvm", "usb",
        ]
        .iter()
        .filter(|name| !self.allows_permission(name))
        .map(|name| name.to_string())
        .collect()
    }
}

pub fn allows(rights: &Option<SessionRights>, name: &str) -> bool {
    rights.as_ref().map_or(true, |r| r.allows_permission(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::serde_json::json;

    fn all_on() -> Value {
        json!({ "rights": {
            "keyboard": true, "clipboard": true, "file_transfer": true, "terminal": true, "commands": true,
            "audio": true, "printing": true, "tunnel": true, "camera": true, "restart": true,
            "block_input": true, "recording": true, "switch_sides": true, "kvm": true, "usb": true, "sensor_reads": true,
        }, "ask_first": false, "when_no_user": "refuse" })
    }

    #[test]
    fn no_rule_means_no_limits() {
        assert_eq!(SessionRights::parse(&Value::Null), None);
        assert_eq!(SessionRights::parse_stored(""), None);
        assert!(allows(&None, "file"));
    }

    #[test]
    fn the_dashboard_answer_is_read_right_by_right() {
        let mut v = all_on();
        v["rights"]["file_transfer"] = json!(false);
        v["rights"]["terminal"] = json!(false);
        let r = SessionRights::parse(&v).unwrap();
        assert!(r.keyboard && r.clipboard && !r.file_transfer && !r.terminal && !r.ask_first);
        assert_eq!(r.taken_away(), vec!["file".to_string(), "terminal".to_string()]);
    }

    #[test]
    fn a_missing_or_odd_answer_takes_rights_away() {
        let mut v = all_on();
        v["rights"].as_object_mut().unwrap().remove("tunnel");
        v["rights"]["keyboard"] = json!("yes");
        v.as_object_mut().unwrap().remove("ask_first");
        let r = SessionRights::parse(&v).unwrap();
        assert!(!r.tunnel && !r.keyboard && r.ask_first);
        assert_eq!(SessionRights::parse_stored("not json"), Some(SessionRights::nothing()));
        assert_eq!(SessionRights::parse(&json!("odd")), Some(SessionRights::nothing()));
    }

    #[test]
    fn nobody_signed_in_connects_only_when_the_rule_asks_and_says_connect() {
        let mut v = all_on();
        v["when_no_user"] = json!("connect");
        assert!(!SessionRights::parse(&v).unwrap().connect_when_nobody);
        v["ask_first"] = json!(true);
        assert!(SessionRights::parse(&v).unwrap().connect_when_nobody);
    }

    #[test]
    fn a_re_check_only_narrows() {
        let mut wide = all_on();
        wide["rights"]["clipboard"] = json!(false);
        let current = SessionRights::parse(&wide);
        let mut update = all_on();
        update["rights"]["audio"] = json!(false);
        let narrowed = SessionRights::narrowed_by(current, SessionRights::parse(&update)).unwrap();
        assert!(!narrowed.clipboard && !narrowed.audio && narrowed.keyboard);
        let still = SessionRights::narrowed_by(current, None).unwrap();
        assert!(!still.clipboard);
        assert_eq!(SessionRights::narrowed_by(None, current), current);
    }
}
