const WEB_CLIENT: &str = "https://web.hoptodesk.com/";
const OFFICIAL_APP_NAME: &str = "HopToDesk";

#[derive(Default)]
pub struct ShareLinkState {
    pub id: String,
    pub key_confirmed: bool,
    pub approve_mode: String,
    pub account_access_only: bool,
    pub team_only: bool,
    pub app_name: String,
    pub own_network: bool,
    pub eu_network: bool,
    pub support_switched_off: bool,
    pub service_stopped: bool,
}

pub fn build(s: &ShareLinkState) -> String {
    let id: String = s.id.chars().filter(|c| !c.is_whitespace()).collect();
    let refused = id.is_empty()
        || !id.chars().all(|c| c.is_ascii_alphanumeric())
        || !s.key_confirmed
        || s.approve_mode == "password"
        || s.account_access_only
        || s.team_only
        || s.app_name != OFFICIAL_APP_NAME
        || (s.own_network && !s.eu_network)
        || s.support_switched_off
        || s.service_stopped;
    if refused {
        return String::new();
    }
    let mut link = format!("{WEB_CLIENT}#id={id}");
    if s.eu_network {
        link.push_str("&net=eu");
    }
    link
}

pub fn is_web_link_for(link: &str, id: &str) -> bool {
    let id: String = id.chars().filter(|c| !c.is_whitespace()).collect();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    let plain = format!("{WEB_CLIENT}#id={id}");
    link == plain || link == format!("{plain}&net=eu")
}

#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub fn for_this_device() -> String {
    let status = crate::ui_interface::get_connect_status();
    if status.id.is_empty() {
        let config_option = |key: &str| hbb_common::config::Config::get_option(key);
        return from_options(hbb_common::config::Config::get_id(), hbb_common::config::Config::get_key_confirmed(), &config_option);
    }
    let synced_option = |key: &str| crate::ui_interface::get_option(key);
    from_options(status.id, status.key_confirmed, &synced_option)
}

#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
fn from_options(id: String, key_confirmed: bool, option: &dyn Fn(&str) -> String) -> String {
    let linked = !option("dashboard_user_id").is_empty();
    let own_network = !option("custom-rendezvous-server").is_empty()
        || !option("custom-api-url").is_empty()
        || !hbb_common::api::local_network_host().is_empty();
    build(&ShareLinkState {
        id,
        key_confirmed,
        approve_mode: option("approve-mode"),
        account_access_only: option("account-access-only") == "Y" && linked,
        team_only: crate::dashboard::team_only_build(),
        app_name: crate::get_app_name(),
        own_network,
        eu_network: crate::session_network::device_on_eu_network(),
        support_switched_off: crate::site_switch::is_off(),
        service_stopped: option("stop-service") == "Y",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_device() -> ShareLinkState {
        ShareLinkState {
            id: "100000001".to_owned(),
            key_confirmed: true,
            app_name: OFFICIAL_APP_NAME.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn link_carries_only_the_id() {
        assert_eq!(build(&open_device()), "https://web.hoptodesk.com/#id=100000001");
    }

    #[test]
    fn grouped_id_gives_the_same_link() {
        let s = ShareLinkState { id: "100 000 001".to_owned(), ..open_device() };
        assert_eq!(build(&s), "https://web.hoptodesk.com/#id=100000001");
    }

    #[test]
    fn eu_network_adds_the_network() {
        let s = ShareLinkState { own_network: true, eu_network: true, ..open_device() };
        assert_eq!(build(&s), "https://web.hoptodesk.com/#id=100000001&net=eu");
    }

    #[test]
    fn hidden_when_the_link_cannot_work_or_must_not_be_offered() {
        let cases = [
            ShareLinkState { key_confirmed: false, ..open_device() },
            ShareLinkState { id: String::new(), ..open_device() },
            ShareLinkState { id: "100000001&password=x".to_owned(), ..open_device() },
            ShareLinkState { approve_mode: "password".to_owned(), ..open_device() },
            ShareLinkState { account_access_only: true, ..open_device() },
            ShareLinkState { team_only: true, ..open_device() },
            ShareLinkState { app_name: "Example Support".to_owned(), ..open_device() },
            ShareLinkState { own_network: true, ..open_device() },
            ShareLinkState { support_switched_off: true, ..open_device() },
            ShareLinkState { service_stopped: true, ..open_device() },
        ];
        for s in cases {
            assert_eq!(build(&s), "");
        }
    }

    #[test]
    fn only_our_web_link_for_the_same_device_passes() {
        assert!(is_web_link_for("https://web.hoptodesk.com/#id=100000001", "100 000 001"));
        assert!(is_web_link_for("https://web.hoptodesk.com/#id=100000001&net=eu", "100000001"));
        assert!(!is_web_link_for("https://web.hoptodesk.com/#id=100000002", "100000001"));
        assert!(!is_web_link_for("https://example.com/#id=100000001", "100000001"));
        assert!(!is_web_link_for("https://web.hoptodesk.com/#id=100000001&password=x", "100000001"));
        assert!(!is_web_link_for("", ""));
    }

    #[test]
    fn click_and_both_modes_keep_the_link() {
        for mode in ["", "click", "password-click"] {
            let s = ShareLinkState { approve_mode: mode.to_owned(), ..open_device() };
            assert!(!build(&s).is_empty(), "{mode}");
        }
    }
}
