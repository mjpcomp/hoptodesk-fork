use hbb_common::message_proto::{login_response, message, misc, Message};

pub enum Outgoing {
    Keep,
    Drop,
    Replace(Message),
}

pub fn limit_to_one_display(msg: &Message, shown: usize) -> Outgoing {
    match &msg.union {
        Some(message::Union::PeerInfo(pi)) => {
            let mut out = msg.clone();
            if let Some(message::Union::PeerInfo(pi_out)) = out.union.as_mut() {
                pi_out.displays = pi.displays.get(shown).cloned().into_iter().collect();
                pi_out.current_display = 0;
            }
            Outgoing::Replace(out)
        }
        Some(message::Union::LoginResponse(lr)) => match &lr.union {
            Some(login_response::Union::PeerInfo(pi)) => {
                let mut out = msg.clone();
                if let Some(message::Union::LoginResponse(lr_out)) = out.union.as_mut() {
                    if let Some(login_response::Union::PeerInfo(pi_out)) = lr_out.union.as_mut() {
                        pi_out.displays = pi.displays.get(shown).cloned().into_iter().collect();
                        pi_out.current_display = 0;
                    }
                }
                Outgoing::Replace(out)
            }
            _ => Outgoing::Keep,
        },
        Some(message::Union::VideoFrame(vf)) => {
            if vf.display as usize != shown {
                return Outgoing::Drop;
            }
            if shown == 0 {
                return Outgoing::Keep;
            }
            let mut out = msg.clone();
            if let Some(message::Union::VideoFrame(vf_out)) = out.union.as_mut() {
                vf_out.display = 0;
            }
            Outgoing::Replace(out)
        }
        Some(message::Union::Misc(m)) => match &m.union {
            Some(misc::Union::SwitchDisplay(s)) => {
                if s.display as usize != shown {
                    return Outgoing::Drop;
                }
                let mut out = msg.clone();
                if let Some(message::Union::Misc(m_out)) = out.union.as_mut() {
                    if let Some(misc::Union::SwitchDisplay(s_out)) = m_out.union.as_mut() {
                        s_out.display = 0;
                    }
                }
                Outgoing::Replace(out)
            }
            Some(misc::Union::FollowCurrentDisplay(_)) => Outgoing::Drop,
            _ => Outgoing::Keep,
        },
        _ => Outgoing::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::message_proto::{DisplayInfo, LoginResponse, Misc, PeerInfo, SwitchDisplay, VideoFrame};

    fn displays() -> Vec<DisplayInfo> {
        vec![
            DisplayInfo { x: -1920, width: 1920, height: 1080, ..Default::default() },
            DisplayInfo { x: 0, width: 2560, height: 1440, ..Default::default() },
        ]
    }

    fn replaced(o: Outgoing) -> Message {
        match o {
            Outgoing::Replace(m) => m,
            _ => panic!("expected a replaced message"),
        }
    }

    #[test]
    fn login_peer_info_lists_only_the_shown_display() {
        let mut lr = LoginResponse::new();
        lr.set_peer_info(PeerInfo { displays: displays(), current_display: 1, ..Default::default() });
        let mut msg = Message::new();
        msg.set_login_response(lr);
        let out = replaced(limit_to_one_display(&msg, 1));
        let pi = out.login_response().peer_info();
        assert_eq!(pi.displays.len(), 1);
        assert_eq!(pi.displays[0].width, 2560);
        assert_eq!(pi.displays[0].x, 0);
        assert_eq!(pi.current_display, 0);
    }

    #[test]
    fn display_updates_list_only_the_shown_display() {
        let mut msg = Message::new();
        msg.set_peer_info(PeerInfo { displays: displays(), ..Default::default() });
        let out = replaced(limit_to_one_display(&msg, 0));
        assert_eq!(out.peer_info().displays.len(), 1);
        assert_eq!(out.peer_info().displays[0].width, 1920);
    }

    #[test]
    fn frames_of_hidden_displays_are_dropped_and_shown_one_is_index_zero() {
        let frame = |d: i32| {
            let mut m = Message::new();
            m.set_video_frame(VideoFrame { display: d, ..Default::default() });
            m
        };
        assert!(matches!(limit_to_one_display(&frame(0), 1), Outgoing::Drop));
        assert_eq!(replaced(limit_to_one_display(&frame(1), 1)).video_frame().display, 0);
        assert!(matches!(limit_to_one_display(&frame(0), 0), Outgoing::Keep));
    }

    #[test]
    fn switch_display_and_cursor_follow() {
        let switch = |d: i32| {
            let mut misc = Misc::new();
            misc.set_switch_display(SwitchDisplay { display: d, ..Default::default() });
            let mut m = Message::new();
            m.set_misc(misc);
            m
        };
        assert!(matches!(limit_to_one_display(&switch(0), 1), Outgoing::Drop));
        assert_eq!(replaced(limit_to_one_display(&switch(1), 1)).misc().switch_display().display, 0);
        let mut misc = Misc::new();
        misc.set_follow_current_display(0);
        let mut m = Message::new();
        m.set_misc(misc);
        assert!(matches!(limit_to_one_display(&m, 1), Outgoing::Drop));
    }
}
