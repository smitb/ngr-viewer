//! Controller input through OpenXR actions.

use crate::app::{Hand, Input};
use anyhow::Result;
use glam::{Quat, Vec2, Vec3};
use openxr as xr;

pub struct Controls {
    actions: xr::ActionSet,
    hands: [xr::Path; 2],
    aim_spaces: [xr::Space; 2],
    _aim: xr::Action<xr::Posef>,
    grab: xr::Action<f32>,
    stick: xr::Action<xr::Vector2f>,
    /// In the order of `BUTTONS`.
    buttons: Vec<xr::Action<bool>>,
    grabbing: [bool; 2],
}

/// Name, description and Touch controller input of each button.
const BUTTONS: [(&str, &str, &str); 7] = [
    ("next_label", "Go to next label", "/user/hand/right/input/a/click"),
    ("fit", "Show whole image", "/user/hand/right/input/b/click"),
    ("grid", "Toggle grid", "/user/hand/left/input/x/click"),
    ("labels", "Toggle labels", "/user/hand/left/input/y/click"),
    ("next_image", "Next image", "/user/hand/right/input/thumbstick/click"),
    ("recenter", "Centre the dome", "/user/hand/left/input/thumbstick/click"),
    ("help", "Toggle help", "/user/hand/left/input/menu/click"),
];

pub struct State {
    /// Aims are in the space passed to `Controls::read`.
    pub input: Input,
    pub recenter: bool,
}

impl Controls {
    pub fn new(instance: &xr::Instance, session: &xr::Session<xr::Vulkan>) -> Result<Controls> {
        let path = |s: &str| instance.string_to_path(s);
        let hands = [path("/user/hand/left")?, path("/user/hand/right")?];
        let actions = instance.create_action_set("viewer", "Viewer", 0)?;
        let aim = actions.create_action::<xr::Posef>("aim", "Point", &hands)?;
        let grab = actions.create_action::<f32>("grab", "Grab the image", &hands)?;
        let stick = actions.create_action::<xr::Vector2f>("stick", "Zoom and pan", &hands)?;
        let buttons = BUTTONS
            .iter()
            .map(|(name, description, _)| actions.create_action::<bool>(name, description, &[]))
            .collect::<xr::Result<Vec<_>>>()?;

        let mut touch = vec![];
        let mut simple = vec![];
        for side in ["left", "right"] {
            let input = |name: &str| path(&format!("/user/hand/{side}/input/{name}"));
            touch.push(xr::Binding::new(&aim, input("aim/pose")?));
            touch.push(xr::Binding::new(&grab, input("trigger/value")?));
            touch.push(xr::Binding::new(&grab, input("squeeze/value")?));
            touch.push(xr::Binding::new(&stick, input("thumbstick")?));
            simple.push(xr::Binding::new(&aim, input("aim/pose")?));
            simple.push(xr::Binding::new(&grab, input("select/click")?));
        }
        for (action, (_, _, input)) in buttons.iter().zip(BUTTONS) {
            touch.push(xr::Binding::new(action, path(input)?));
        }
        instance
            .suggest_interaction_profile_bindings(path("/interaction_profiles/oculus/touch_controller")?, &touch)?;
        instance.suggest_interaction_profile_bindings(path("/interaction_profiles/khr/simple_controller")?, &simple)?;
        session.attach_action_sets(&[&actions])?;
        let aim_spaces = [
            aim.create_space(session, hands[0], xr::Posef::IDENTITY)?,
            aim.create_space(session, hands[1], xr::Posef::IDENTITY)?,
        ];
        Ok(Controls { actions, hands, aim_spaces, _aim: aim, grab, stick, buttons, grabbing: [false; 2] })
    }

    pub fn read(&mut self, session: &xr::Session<xr::Vulkan>, space: &xr::Space, time: xr::Time) -> Result<State> {
        match session.sync_actions(&[(&self.actions).into()]) {
            // Another program has the input focus: all actions read as inactive.
            Ok(()) | Err(xr::sys::Result::SESSION_NOT_FOCUSED) => {}
            Err(e) => return Err(e.into()),
        }
        let mut input = Input::default();
        for (i, hand) in input.hands.iter_mut().enumerate() {
            let location = self.aim_spaces[i].locate(space, time)?;
            let valid = xr::SpaceLocationFlags::ORIENTATION_VALID | xr::SpaceLocationFlags::POSITION_VALID;
            let aim = location.location_flags.contains(valid).then(|| {
                let (p, q) = (location.pose.position, location.pose.orientation);
                let forward = Quat::from_xyzw(q.x, q.y, q.z, q.w) * Vec3::NEG_Z;
                (Vec3::new(p.x, p.y, p.z), forward)
            });
            // Letting go takes a clearer gesture than holding on.
            let pull = self.grab.state(session, self.hands[i])?.current_state;
            self.grabbing[i] = pull > if self.grabbing[i] { 0.35 } else { 0.6 };
            let stick = self.stick.state(session, self.hands[i])?.current_state;
            *hand = Hand { aim, grab: self.grabbing[i], stick: Vec2::new(stick.x, stick.y) };
        }
        let mut pressed = [false; BUTTONS.len()];
        for (pressed, action) in pressed.iter_mut().zip(&self.buttons) {
            let state = action.state(session, xr::Path::NULL)?;
            *pressed = state.is_active && state.changed_since_last_sync && state.current_state;
        }
        let recenter;
        [input.next_label, input.fit, input.grid, input.labels, input.next_image, recenter, input.help] = pressed;
        Ok(State { input, recenter })
    }
}
