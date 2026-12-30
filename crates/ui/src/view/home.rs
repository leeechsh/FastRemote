//! 首页: the account this computer is signed in with, its computers with a button that connects
//! each, and this one. The form that opens under a device is the one of 局域网 (devices.rs), and
//! what opens after 连接 is the session window like from anywhere else.

use super::remote::{login_text, note};
use super::*;
use uulan_core::proto::DEFAULT_PORT;
use uulan_core::remote::SCHEME;

/// Its answer to a wrong password starts with this (`uulan_core::session`).
const WRONG_PASSWORD: &str = "密码不对";

impl MainView {
    pub(super) fn home_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let r = &self.state.read(cx).remote;
        let page = v_flex().gap_5();
        if !r.available {
            // Not read yet: a moment after the start.
            return page.into_any_element();
        }
        if r.gateway.is_none() {
            return page.child(self.sign_in_card(cx)).children(self.this_computer(cx)).into_any_element();
        }
        page.child(self.account_card(cx)).child(self.my_devices(cx)).children(self.this_computer(cx)).into_any_element()
    }

    /// Nobody is signed in: that comes first.
    fn sign_in_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let signing = s.signing_in.is_some();
        let (error, said) = (s.remote_error.clone(), s.remote_note.clone());
        let text = match said {
            Some(n) => n,
            None if s.remote.token_ended => "以前用 FastPeer 登录配置的登录已停用，请改用 Microsoft 账号登录。".into(),
            None => "同一账号下的电脑会自动出现在这里，点一下就能远程控制，不用在同一局域网，也不用记 IP。".into(),
        };
        let button = if signing {
            Button::new("home-sign-in-cancel")
                .outline()
                .label("取消")
                .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.cancel_sign_in(cx))))
        } else {
            Button::new("home-sign-in").primary().label("使用 Microsoft 登录").on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |s, cx| s.remote_sign_in(uulan_core::account::DEFAULT_PROVIDER, cx))
            }))
        };
        let lan = Button::new("home-lan").link().small().text_decoration_0().label("不登录，只连局域网里的电脑").on_click(cx.listener(|this, _, _, cx| {
            this.go(Page::Devices, cx)
        }));
        group(&theme)
            .items_center()
            .px_6()
            .py_8()
            .gap_3()
            .child(Icon::new(IconName::MonitorSmartphone).size(px(36.)).text_color(theme.link))
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("登录后控制你的电脑"))
            .child(note(text, &theme).max_w(px(420.)).text_center())
            .children(error.map(|e| div().max_w(px(420.)).text_sm().text_center().text_color(theme.danger).child(e)))
            .child(div().pt_2().child(button))
            .when(!signing, |d| d.child(lan))
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.page = page;
            cx.notify();
        });
    }

    fn account_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let r = &s.remote;
        let gateway = r.gateway.clone().unwrap_or_default();
        let who = r.account.as_ref().map_or_else(|| "自建网关".into(), |a| if a.label.is_empty() { a.who() } else { a.label.clone() });
        let provider = r.account.as_ref().map_or(gateway.as_str(), |a| uulan_core::account::provider_name(&a.provider)).to_string();
        // (On Windows the system host has a login of its own.)
        let login = if r.host.login.online { &r.host.login } else { &r.login };
        let (online, said) = login_text(login);
        let (color, said) = match &s.remote_error {
            Some(e) => (theme.danger, e.clone()),
            None if online => (theme.success, said),
            None if login.running || login.error.is_some() => (theme.warning, said),
            None => (theme.muted_foreground.opacity(0.6), said),
        };
        let initial: String = who.chars().next().unwrap_or('?').to_uppercase().collect();
        h_flex()
            .gap_3()
            .child(
                div()
                    .size(px(38.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.link.opacity(0.16))
                    .text_color(theme.link)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(initial),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_0p5()
                    .child(h_flex().gap_2().child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(who)).child(note(provider, &theme)))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(status_item(color, said))),
            )
            .child(Button::new("home-account").ghost().small().label("管理账号").on_click(cx.listener(|this, _, _, cx| this.go(Page::Settings, cx))))
    }

    /// 我的设备: what is reached through the gateway.
    fn my_devices(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let mut devices = s.my_devices();
        // One that was typed, and one connected to by that: not saved before the session ends.
        for node in self.home_open.iter().map(String::as_str).chain(s.running.iter().filter_map(|r| node_of(&r.addr))) {
            if !devices.iter().any(|d| d.node == node) {
                devices.insert(0, Mine { node: node.into(), name: String::new(), saved: None, paired: false, mate: false, online: None });
            }
        }
        let account = s.remote.account.is_some();
        let own = s.remote.book.node.clone();
        let refused = s.message.as_ref().filter(|m| self.adding_node && m.error).map(|m| m.text.clone());
        let open = devices.iter().position(|d| self.is_open(&d.node, cx));

        let add = Button::new("add-device").icon(IconName::Plus).label("添加设备").link().small().text_decoration_0().on_click(cx.listener(
            |this, _, window, cx| {
                this.adding_node = !this.adding_node;
                this.state.update(cx, |s, _| s.message = None);
                if this.adding_node {
                    this.add_node.update(cx, |i, cx| i.set_value("", window, cx));
                    let f = this.add_node.read(cx).focus_handle(cx);
                    f.focus(window, cx);
                }
                cx.notify();
            },
        ));
        let head = h_flex().px_1().h(px(28.)).justify_between().child(
            h_flex()
                .gap_2()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("我的设备"))
                .when(!devices.is_empty(), |d| d.child(note(devices.len().to_string(), &theme))),
        );
        let mut list = list_group(&theme);
        if self.adding_node {
            list = list.child(
                v_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .children(refused.map(|e| div().text_sm().text_color(theme.danger).child(e)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.add_node).flex_1())
                            .child(Button::new("add-device-ok").primary().label("下一步").on_click(cx.listener(|this, _, window, cx| this.add_device(window, cx))))
                            .child(Button::new("add-device-cancel").ghost().label("取消").on_click(cx.listener(|this, _, _, cx| {
                                this.adding_node = false;
                                cx.notify();
                            }))),
                    )
                    .child(note(
                        if account {
                            "同一账号的电脑会自动出现，不用添加。这里用来添加要先配对的电脑：输入它「本机」页上的设备名"
                        } else {
                            "那台电脑「设置 › 远程连接」里的设备名。第一次连接要先配对"
                        },
                        &theme,
                    )),
            );
        }
        if devices.is_empty() && !self.adding_node {
            list = list.child(
                v_flex()
                    .px_3()
                    .py_3()
                    .gap_1()
                    .child(div().child(if account { "账号里还没有别的电脑" } else { "还没有配对的电脑" }))
                    .child(note(
                        if account {
                            "在另一台电脑上用同一账号登录 FastRemote，再在它的首页打开「允许我的设备控制这台电脑」，它就会出现在这里。".to_string()
                        } else {
                            format!("在另一台电脑上打开 FastRemote，在它的首页打开「允许我的设备控制这台电脑」，再点「添加设备」输入它的设备名。本机的设备名：{own}")
                        },
                        &theme,
                    )),
            );
        }
        for (i, d) in devices.into_iter().enumerate() {
            list = list.child(self.my_device(i, d, open == Some(i), account, cx));
        }
        v_flex()
            .gap_2()
            .child(head.child(add))
            .child(list)
    }

    /// Its form is open: asked for, or the password it was tried with is wrong.
    fn is_open(&self, node: &str, cx: &App) -> bool {
        let here = self.target.as_ref().is_some_and(|(a, _)| node_of(a) == Some(node));
        let message = self.state.read(cx).message.as_ref();
        here && (self.home_open.as_deref() == Some(node) || message.is_some_and(|m| m.error && m.text.starts_with(WRONG_PASSWORD)))
    }

    fn my_device(&mut self, i: usize, d: Mine, open: bool, account: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        let addr = format!("{SCHEME}{}", d.node);
        let session = s.session_for(&addr, DEFAULT_PORT).map(|r| r.connected());
        let new_key = s.remote.new_keys.contains(&d.node);
        let named = !d.name.is_empty() && d.name != d.node;
        let mut parts: Vec<String> = named.then(|| d.node.clone()).into_iter().collect();
        if !named && d.online.is_none() {
            parts.push("经网关连接".into());
        }
        // (One in a session is reached, whatever the gateway last said.)
        let offline = d.online == Some(false) && session != Some(true);
        let online = d.online.filter(|_| session.is_none()).map(|online| {
            let (color, text) = if online { (theme.success, "在线") } else { (theme.muted_foreground.opacity(0.5), "离线") };
            status_item(color, text.into())
        });
        match session {
            Some(true) => parts.push("正在控制".into()),
            Some(false) => parts.push("正在连接…".into()),
            None if new_key => parts.push("设备密钥变了，需要确认".into()),
            None if !d.paired && !account => parts.push("下次连接时要重新配对".into()),
            None => {}
        }
        let title = if named { d.name.clone() } else { d.node.clone() };
        let os = os_name(d.saved.as_ref().and_then(|h| h.os));
        let text = v_flex()
            .flex_1()
            .min_w(px(0.))
            .gap_0p5()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_weight(FontWeight::MEDIUM).when(offline, |d| d.text_color(theme.muted_foreground)).child(title))
                    .when(!os.is_empty(), |d| d.child(tag(os, &theme))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(if new_key { theme.warning } else { theme.muted_foreground })
                    .children(online)
                    .children((!parts.is_empty()).then(|| parts.join("  ·  "))),
            );
        let action = match session {
            Some(c) => self.disconnect_button(("mine-stop", i), &addr, DEFAULT_PORT, c, cx).into_any_element(),
            // (With its form open, that has the button.)
            None if open || new_key => div().into_any_element(),
            None => {
                let d = d.clone();
                // Not kept from trying: it may have come online just now.
                Button::new(("mine-connect", i))
                    .map(|b| if offline { b.outline() } else { b.primary() })
                    .small()
                    .label("连接")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.connect_mine(&d, window, cx);
                    }))
                    .into_any_element()
            }
        };
        let toggled = d.clone();
        let row = list_row(("mine", i), open, &theme)
            .child(Icon::new(IconName::Monitor).text_color(if session == Some(true) { theme.success } else if offline { theme.muted_foreground } else { theme.link }))
            .child(text)
            .child(action)
            .child(Icon::new(if open { IconName::ChevronUp } else { IconName::ChevronDown }).small().text_color(theme.muted_foreground))
            .on_click(cx.listener(move |this, _, window, cx| {
                if open {
                    this.home_open = None;
                    this.state.update(cx, |s, _| s.message = None);
                    cx.notify();
                } else {
                    this.open_mine(&toggled, window, cx);
                }
            }));
        if !open {
            // What the last connection to it came to. (Open, the form says it; a new key has a card.)
            let last = self.target.as_ref().is_some_and(|(a, _)| *a == addr) && !new_key && !self.adding_node;
            let ended = self.state.read(cx).message.as_ref().filter(|_| last).map(|m| {
                div().pl(px(40.)).pr_3().pb_2().text_sm().text_color(if m.error { theme.danger } else { theme.muted_foreground }).child(m.text.clone())
            });
            return v_flex().child(row).children(ended).when(new_key, |v| v.child(self.new_key_card(&d.node, cx))).into_any_element();
        }
        let below = self.device_links(i, &d, session.is_some(), cx);
        v_flex()
            .child(row)
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .when(new_key, |v| v.child(self.new_key_card(&d.node, cx)))
                    .child(self.connect_form(cx))
                    .child(below),
            )
            .into_any_element()
    }

    /// What was known of this computer isn't so any more: only the person can tell why.
    fn new_key_card(&self, node: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let owned = node.to_string();
        let trust = Button::new("home-trust-key").outline().small().label("信任新密钥").on_click(cx.listener(move |this, _, _, cx| {
            this.state.update(cx, |s, cx| s.trust_new_key(&owned, cx))
        }));
        h_flex()
            .mx_1()
            .my_1()
            .px_3()
            .py_2()
            .gap_4()
            .rounded(px(6.))
            .bg(theme.warning.opacity(0.12))
            .child(div().flex_1().min_w(px(0.)).text_sm().child(
                "它的设备密钥和你上次连接时不同。你在那台电脑上重装过 FastRemote 或系统，就可以信任；没有的话先别信任，可能有人在冒充它。",
            ))
            .child(div().flex_none().child(trust))
    }

    /// Under the form: what is kept for the device, to be let go.
    fn device_links(&self, i: usize, d: &Mine, busy: bool, cx: &mut Context<Self>) -> Div {
        let addr = format!("{SCHEME}{}", d.node);
        let password = d.saved.as_ref().is_some_and(|h| !h.password.is_empty());
        let link = |id: &'static str, text: &'static str| Button::new((id, i)).link().small().text_decoration_0().label(text);
        let links = h_flex().px_1().gap_4();
        if busy {
            return links;
        }
        links
            .when(password, |l| {
                let addr = addr.clone();
                l.child(link("mine-forget", "忘掉密码").on_click(cx.listener(move |this, _, window, cx| {
                    this.password.update(cx, |i, cx| i.set_value("", window, cx));
                    this.state.update(cx, |s, cx| s.forget_password(&addr, cx));
                })))
            })
            .when(d.paired, |l| {
                let node = d.node.clone();
                l.child(link("mine-unpair", "取消配对").on_click(cx.listener(move |this, _, _, cx| this.state.update(cx, |s, cx| s.unpair_host(&node, cx)))))
            })
            .when(!d.paired && !d.mate, |l| {
                l.child(link("mine-remove", "从列表移除").on_click(cx.listener(move |this, _, _, cx| {
                    (this.target, this.picked, this.home_open) = (None, None, None);
                    this.state.update(cx, |s, cx| {
                        s.forget(&addr, DEFAULT_PORT);
                        cx.notify();
                    });
                })))
            })
    }

    /// Whether those computers may control this one, and what they need for it.
    fn this_computer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        if !s.host_supported() {
            return None;
        }
        let r = &s.remote;
        let (signed_in, on) = (r.gateway.is_some(), s.host_on && r.book.allow);
        let (color, text) = if let Some(e) = &s.host_error {
            (theme.danger, e.clone())
        } else if let Some(p) = &s.host_peer {
            (theme.success, format!("正在被控制：{}", p.text.split(" · ").next().unwrap_or(&p.text)))
        } else if let Some(w) = s.host_warning() {
            (theme.warning, w.short.into())
        } else if on && signed_in {
            let (online, said) = login_text(&r.host.login);
            if online { (theme.success, "随时可以连进来".into()) } else { (theme.warning, said) }
        } else if s.host_on {
            (theme.success, "现在只有局域网里的设备能连进来".into())
        } else {
            (theme.muted_foreground.opacity(0.6), "现在别的设备连不进来".into())
        };
        let name = s.platform.device_name.clone();
        let node = r.book.node.clone();
        let (pw, shown) = (s.cfg.host.password.clone(), self.show_host_password);
        let host_on = s.host_on;
        let more = Button::new("home-host").link().small().text_decoration_0().label("更多设置").on_click(cx.listener(|this, _, _, cx| this.go(Page::Host, cx)));
        let head = h_flex().px_1().h(px(28.)).justify_between().child(
            div().text_base().font_weight(FontWeight::SEMIBOLD).child("这台电脑"),
        );
        let who = h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .child(Icon::new(IconName::Laptop).text_color(theme.link))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap_0p5()
                    .child(h_flex().gap_2().child(div().font_weight(FontWeight::MEDIUM).child(name)).when(signed_in, |d| d.child(note(node, &theme))))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(status_item(color, text))),
            );
        let mut g = group(&theme).child(who);
        if signed_in {
            g = g.child(setting_row(
                "允许我的设备控制这台电脑",
                Some(if r.account.is_some() && !r.book.pair_only { "同一账号的电脑，在哪都能连，连接时要输入下面的密码" } else { "配对过的电脑，在哪都能连，连接时要输入下面的密码" }.into()),
                Switch::new("home-allow").checked(on).on_click(cx.listener(|this, c: &bool, _, cx| {
                    let c = *c;
                    this.state.update(cx, |s, cx| s.set_reachable_by_mine(c, cx));
                })),
                false,
                &theme,
            ));
        }
        if host_on {
            let copied = pw.clone();
            g = g.child(info_row(
                "本机密码",
                h_flex()
                    .gap_1()
                    .child(div().font_family(theme.mono_font_family.clone()).min_w(px(80.)).child(if shown || pw.is_empty() { pw } else { "••••••".into() }))
                    .child(
                        Button::new("home-pw-show")
                            .icon(if shown { IconName::EyeOff } else { IconName::Eye })
                            .ghost()
                            .xsmall()
                            .tooltip(if shown { "隐藏" } else { "显示" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_host_password = !this.show_host_password;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("home-pw-copy")
                            .icon(IconName::Copy)
                            .ghost()
                            .xsmall()
                            .tooltip("复制密码")
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))),
                    ),
                false,
                &theme,
            ));
        }
        Some(v_flex().gap_2().child(head.child(more)).child(g).into_any_element())
    }

    /// Opens the form for a device, at its password if that isn't known.
    fn open_mine(&mut self, d: &Mine, window: &mut Window, cx: &mut Context<Self>) {
        self.pick((format!("{SCHEME}{}", d.node), DEFAULT_PORT), d.saved.clone(), window, cx);
        self.home_open = Some(d.node.clone());
        if self.password.read(cx).value().is_empty() {
            let f = self.password.read(cx).focus_handle(cx);
            f.focus(window, cx);
        }
        cx.notify();
    }

    /// For the preview tool: the device whose form shows.
    #[cfg(feature = "preview")]
    pub fn open_device(&self, cx: &App) -> Option<String> {
        self.state.read(cx).my_devices().into_iter().map(|d| d.node).find(|n| self.is_open(n, cx))
    }

    /// For the preview tool: one that was picked, its form open or not.
    #[cfg(feature = "preview")]
    pub fn show_mine(&mut self, node: Option<&str>, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.state.update(cx, |s, _| s.message.take());
        (self.target, self.home_open) = (None, None);
        if let Some(d) = self.state.read(cx).my_devices().into_iter().find(|d| Some(d.node.as_str()) == node) {
            self.open_mine(&d, window, cx);
        }
        if !open {
            self.home_open = None;
        }
        self.state.update(cx, |s, _| s.message = message);
        cx.notify();
    }

    /// 连接: at once with the password it was connected with before, or asks for it.
    fn connect_mine(&mut self, d: &Mine, window: &mut Window, cx: &mut Context<Self>) {
        self.open_mine(d, window, cx);
        if !self.password.read(cx).value().is_empty() {
            self.home_open = None;
            self.connect(cx);
        }
    }

    /// `addr` was typed elsewhere: one reached through the gateway has its form here.
    pub(super) fn open_on_home(&mut self, addr: &str, cx: &mut Context<Self>) {
        if let Some(node) = node_of(addr).filter(|_| self.state.read(cx).remote.available) {
            self.home_open = Some(node.into());
            self.go(Page::Home, cx);
        }
    }

    /// The name typed under 添加设备: a device like the others from here on, once connected to.
    pub(super) fn add_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.add_node.read(cx).value().trim().to_string();
        let node = typed.strip_prefix(SCHEME).unwrap_or(&typed).to_string();
        if let Err(why) = uulan_core::remote::check_node(&node) {
            self.state.update(cx, |s, cx| {
                s.set_message(true, why);
                cx.notify();
            });
            return;
        }
        self.adding_node = false;
        let known = self.state.read(cx).my_devices().into_iter().find(|d| d.node == node);
        self.open_mine(&known.unwrap_or(Mine { node, name: String::new(), saved: None, paired: false, mate: false, online: None }), window, cx);
    }
}
