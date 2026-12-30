//! 远程连接 on the pages: the login in 设置, this computer as a host on 本机, and pairing, which
//! shows on top of every page.

use super::*;
use uulan_core::proto::DEFAULT_PORT;
use uulan_core::remote::{PairStep, Paired, Status, SCHEME};

const CODE_TRIES: u8 = 3;

/// A box on top of the page that wants an answer.
fn ask_card(title: String, theme: &Theme) -> Div {
    v_flex()
        .gap_2()
        .px_4()
        .py_3()
        .rounded(px(7.))
        .border_1()
        .border_color(theme.primary.opacity(0.3))
        .bg(theme.primary.opacity(0.07))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
}

fn note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().text_sm().text_color(theme.muted_foreground).child(text.into())
}

/// "123456" as people read it out: "123 456".
fn spaced(code: &str) -> String {
    match code.split_at_checked(3) {
        Some((a, b)) => format!("{a} {b}"),
        None => code.into(),
    }
}

fn login_text(s: &Status) -> (bool, String) {
    match (s.online, s.running, &s.error) {
        (true, ..) => (true, "已连上网关".into()),
        (false, true, Some(e)) => (false, format!("没有连上网关，正在重试：{e}")),
        (false, true, None) => (false, "正在连接网关…".into()),
        (false, false, Some(e)) => (false, format!("没有连上网关：{e}")),
        (false, false, None) => (false, "连接远程电脑时会自动登录".into()),
    }
}

impl MainView {
    /// A device wants to be allowed to control this computer.
    pub(super) fn pair_request_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.state.read(cx).remote.host.request.clone()?;
        let theme = cx.theme().clone();
        let who = if r.name.is_empty() { r.node.clone() } else { format!("{}（{}）", r.name, r.node) };
        let id = r.id;
        let yes = cx.listener(move |this, _, _, cx| this.state.update(cx, |s, cx| s.answer_pairing(id, true, cx)));
        let no = cx.listener(move |this, _, _, cx| this.state.update(cx, |s, cx| s.answer_pairing(id, false, cx)));
        let card = ask_card(format!("「{who}」想配对，以便控制这台电脑"), &theme)
            .child(
                h_flex()
                    .gap_3()
                    .child(div().text_sm().text_color(theme.muted_foreground).child("配对码"))
                    .child(div().font_family(theme.mono_font_family.clone()).text_2xl().child(spaced(&r.code))),
            )
            .child(note(
                "先在那台设备上输入这个配对码。等那边提示「配对码一致」以后，再点「允许」。不是你自己的操作，就点「拒绝」。\
                 配对以后，对方连接时仍然要输入本机的密码。",
                &theme,
            ))
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(Button::new("pair-allow").primary().small().label("允许").on_click(yes))
                    .child(Button::new("pair-refuse").outline().small().label("拒绝").on_click(no)),
            );
        Some(card.into_any_element())
    }

    pub(super) fn enter_pair_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.pair_code.read(cx).value().to_string();
        if code.trim().is_empty() {
            return;
        }
        self.pair_code.update(cx, |i, cx| i.set_value("", window, cx));
        self.state.update(cx, |s, _| s.type_code(&code));
    }

    /// Pairing with a computer to control.
    pub(super) fn pairing_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.state.read(cx);
        let p = s.pairing.as_ref()?;
        let (node, step) = (p.node.clone(), p.step.clone());
        let theme = cx.theme().clone();
        let cancel = Button::new("pair-cancel").ghost().small().label("取消").on_click(cx.listener(|this, _, window, cx| {
            this.pair_code.update(cx, |i, cx| i.set_value("", window, cx));
            this.state.update(cx, |s, cx| {
                s.cancel_pairing();
                cx.notify();
            });
        }));
        let card = ask_card(format!("第一次连接「{node}」，需要配对"), &theme);
        let card = match step {
            PairStep::Calling => card.child(note("正在联系那台电脑…", &theme)).child(h_flex().child(cancel)),
            PairStep::TypeCode(wrong) => card
                .child(note("那台电脑上的 FastRemote 会显示一个配对码。在这里输入它：", &theme))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Input::new(&self.pair_code).w(px(150.)))
                        .child(
                            Button::new("pair-code")
                                .primary()
                                .small()
                                .label("确定")
                                .on_click(cx.listener(|this, _, window, cx| this.enter_pair_code(window, cx))),
                        )
                        .child(cancel),
                )
                .when(wrong > 0, |d| {
                    let left = CODE_TRIES.saturating_sub(wrong);
                    d.child(div().text_sm().text_color(theme.danger).child(format!("配对码不对，还能再试 {left} 次")))
                }),
            PairStep::Waiting => card.child(note("配对码一致。请在那台电脑上点「允许」。", &theme)).child(h_flex().child(cancel)),
        };
        Some(card.into_any_element())
    }

    /// What the device at `addr` is called, as in 我的设备 if it is there.
    pub(super) fn name_of(&self, addr: &str, port: u16, cx: &App) -> String {
        let Some(node) = node_of(addr) else { return target_string(addr, port) };
        let s = self.state.read(cx);
        let paired = s.remote.book.hosts.iter().filter(|p| p.node == node).map(|p| &p.name);
        let mates = s.remote.mates.iter().filter(|m| m.node == node).map(|m| &m.name);
        let saved = s.cfg.host(addr, port).map(|h| &h.name);
        paired.chain(mates).chain(saved).find(|n| !n.is_empty()).cloned().unwrap_or_else(|| node.into())
    }

    /// 我的设备 on the 设备 page: the computers reached through FastPeer (paired, or connected to
    /// by name), first, since they can be reached from anywhere. None in a build without the engine.
    pub(super) fn my_devices_block(&mut self, target: Option<&(String, u16)>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        if !s.remote.available {
            return None;
        }
        let r = s.remote.clone();
        let signing = s.signing_in.is_some();
        let note_text = s.remote_note.clone();
        // Paired ones, then those connected to by name and not paired (now or any more).
        // (node, name for people, what is saved for it, paired)
        let mut devices: Vec<(String, String, Option<SavedHost>, bool)> = r
            .book
            .hosts
            .iter()
            .map(|p| {
                let saved = s.cfg.host(&format!("{SCHEME}{}", p.node), DEFAULT_PORT).cloned();
                let name = Some(p.name.clone()).filter(|n| !n.is_empty()).or_else(|| saved.as_ref().map(|h| h.name.clone())).unwrap_or_default();
                (p.node.clone(), name, saved, true)
            })
            .collect();
        for h in s.cfg.hosts.iter().filter(|h| node_of(&h.addr).is_some()) {
            let node = node_of(&h.addr).unwrap_or_default().to_string();
            if !devices.iter().any(|(n, ..)| *n == node) {
                devices.push((node, h.name.clone(), Some(h.clone()), false));
            }
        }
        // Then the account's other computers, as the login site tells: none of them needs adding.
        let mine = [r.book.node.as_str(), r.host.node.as_str()];
        for m in r.mates.iter().filter(|m| !mine.contains(&m.node.as_str())) {
            match devices.iter_mut().find(|(n, ..)| *n == m.node) {
                Some((_, name, ..)) if name.is_empty() => *name = m.name.clone(),
                Some(_) => {}
                None => {
                    let saved = s.cfg.host(&format!("{SCHEME}{}", m.node), DEFAULT_PORT).cloned();
                    devices.push((m.node.clone(), m.name.clone(), saved, false));
                }
            }
        }
        let sessions: Vec<(String, bool)> = s.running.iter().map(|x| (x.addr.clone(), x.connected())).collect();
        let add = Button::new("add-device").icon(IconName::Plus).label("添加设备").ghost().small().on_click(cx.listener(|this, _, window, cx| {
            this.adding_node = !this.adding_node;
            if this.adding_node {
                this.add_node.update(cx, |i, cx| i.set_value("", window, cx));
                let f = this.add_node.read(cx).focus_handle(cx);
                f.focus(window, cx);
            }
            cx.notify();
        }));
        let signed_in = r.gateway.is_some();
        let account = r.account.is_some();
        let header = page_header(
            "我的设备",
            if account { "同一账号里的电脑，不在同一局域网也能连" } else { "配对过的电脑，不在同一局域网也能连" },
            signed_in.then(|| add.into_any_element()),
            &theme,
        );

        let mut list = list_group(&theme);
        if !signed_in {
            let sign_in = Button::new("home-sign-in").primary().small().label("使用 Microsoft 登录").on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |s, cx| s.remote_sign_in(uulan_core::account::DEFAULT_PROVIDER, cx))
            }));
            let cancel = Button::new("home-sign-in-cancel")
                .outline()
                .small()
                .label("取消")
                .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.cancel_sign_in(cx))));
            let text = match (signing, note_text) {
                (true, Some(n)) => n,
                _ => "登录后，同一账号下的电脑可以互相远程控制，不用在同一局域网，也不用记 IP。".into(),
            };
            list = list.child(
                h_flex()
                    .px_3()
                    .py_3()
                    .gap_4()
                    .justify_between()
                    .child(div().flex_1().min_w(px(0.)).text_sm().text_color(theme.muted_foreground).child(text))
                    .child(if signing { cancel.into_any_element() } else { sign_in.into_any_element() }),
            );
        } else if devices.is_empty() && !self.adding_node {
            list = list.child(
                v_flex()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(if account {
                        "账号里还没有别的电脑。在另一台电脑上用同一账号登录 FastRemote，它就会出现在这里。要从这里控制它，在它的「本机」页打开「允许同一账号的设备从外面控制」，不用配对"
                    } else {
                        "还没有配对的设备。在另一台电脑上打开 FastRemote，在它的「本机」页打开「允许配对过的设备从外面控制」，再点上面的「添加设备」，输入它的设备名。"
                    })
                    .child(format!("本机的设备名：{}", r.book.node)),
            );
        }
        // Signed out, none of them can be reached: only the way back in.
        if !signed_in {
            devices.clear();
        }
        for (i, (node, name, saved, paired)) in devices.iter().enumerate() {
            let addr = format!("{SCHEME}{node}");
            let selected = target.is_some_and(|(a, _)| *a == addr);
            let session = sessions.iter().find(|(a, _)| *a == addr).map(|(_, c)| *c);
            let named = !name.is_empty() && name != node;
            let title = if named { name.clone() } else { node.clone() };
            let mut sub = if named { node.clone() } else { "经 FastPeer 网关连接".into() };
            match session {
                Some(true) => sub += "  ·  正在控制",
                Some(false) => sub += "  ·  正在连接…",
                None if !paired && !account => sub += "  ·  下次连接时要重新配对",
                None => {}
            }
            let os = os_name(saved.as_ref().and_then(|h| h.os));
            let row = list_row(("mine", i), selected, &theme)
                .child(dot(match session {
                    Some(true) => theme.success,
                    Some(false) => theme.ring,
                    None => theme.primary.opacity(0.6),
                }))
                .child(card_text(title, sub, os, true, &theme))
                .children(session.map(|c| self.disconnect_button(("mine-stop", i), &addr, DEFAULT_PORT, c, cx)));
            let saved = saved.clone();
            list = list.child(row.on_click(cx.listener(move |this, _, window, cx| this.pick((addr.clone(), DEFAULT_PORT), saved.clone(), window, cx))));
        }
        if signed_in && self.adding_node {
            list = list.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .child(Input::new(&self.add_node).w(px(260.)))
                    .child(Button::new("add-device-ok").primary().small().label("添加").on_click(cx.listener(|this, _, window, cx| this.add_device(window, cx))))
                    .child(Button::new("add-device-cancel").ghost().small().label("取消").on_click(cx.listener(|this, _, _, cx| {
                        this.adding_node = false;
                        cx.notify();
                    })))
                    .child(div().text_sm().text_color(theme.muted_foreground).child("那台电脑「设置 › 远程连接」里的设备名")),
            );
        }
        Some(v_flex().gap_3().child(header).child(list).into_any_element())
    }

    /// The name typed under 添加设备: into the connect form, where its password goes next.
    pub(super) fn add_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.add_node.read(cx).value().trim().to_string();
        let node = typed.strip_prefix(SCHEME).unwrap_or(&typed).to_string();
        if let Err(why) = uulan_core::remote::check_node(&node) {
            self.state.update(cx, |s, _| s.set_message(true, why));
            return;
        }
        self.adding_node = false;
        let addr = format!("{SCHEME}{node}");
        let saved = self.state.read(cx).cfg.host(&addr, DEFAULT_PORT).cloned();
        self.pick((addr, DEFAULT_PORT), saved, window, cx);
        let f = self.password.read(cx).focus_handle(cx);
        f.focus(window, cx);
        let pairs = uulan_core::remote::needs_pairing(&node);
        let then = if pairs { "。第一次连接要先配对" } else { "" };
        self.state.update(cx, |s, _| s.set_message(false, format!("输入「{node}」的密码后点「连接」{then}")));
    }

    /// The paired devices in `list`, each with a button that removes it.
    fn paired_rows(
        &self,
        id: &'static str,
        what: &'static str,
        list: &[Paired],
        theme: &Theme,
        remove: fn(&mut AppState, &Paired, &mut Context<AppState>),
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let row = |(i, p): (usize, &Paired)| {
            let owned = p.clone();
            let title = if p.name.is_empty() { p.node.clone() } else { p.name.clone() };
            let button = Button::new((id, i)).outline().small().label("移除").on_click(cx.listener(move |this, _, _, cx| {
                this.state.update(cx, |s, cx| remove(s, &owned, cx));
            }));
            let desc = if p.name.is_empty() { what.to_string() } else { format!("{}  ·  {what}", p.node) };
            setting_row(title, Some(desc.into()), button, false, theme).into_any_element()
        };
        list.iter().enumerate().map(row).collect()
    }

    /// 远程连接 on the 本机 page.
    pub(super) fn remote_host_block(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        if !s.remote.available {
            return None;
        }
        let (r, host_on) = (s.remote.clone(), s.host_on);
        let account = r.account.is_some();
        let (title, desc) = if account && !r.book.pair_only {
            ("允许同一账号的设备从外面控制这台电脑", "不在同一局域网时也能连接，经 FastPeer 网关互相找到，画面和操作在两台电脑之间直接加密传输。同一账号的设备不用配对，连接时仍要输入密码。")
        } else {
            ("允许配对过的设备从外面控制这台电脑", "不在同一局域网时也能连接，经 FastPeer 网关互相找到，画面和操作在两台电脑之间直接加密传输。新设备要先在这里点「允许」配对。")
        };
        let mut g = group(&theme).child(setting_row(
            title,
            Some(desc.into()),
            Switch::new("host-remote").checked(r.book.allow).on_click(cx.listener(|this, c: &bool, _, cx| {
                let c = *c;
                this.state.update(cx, |s, cx| s.set_remote_allowed(c, cx));
            })),
            true,
            &theme,
        ));
        if account && r.book.allow {
            g = g.child(setting_row(
                "同一账号的设备也要先配对",
                Some("打开后，同一账号的设备第一次连接也要在这里点「允许」。账号可能被别人登录，或几个人共用一个账号时打开。".into()),
                Switch::new("host-pair-only").checked(r.book.pair_only).on_click(cx.listener(|this, c: &bool, _, cx| {
                    let c = *c;
                    this.state.update(cx, |s, cx| s.set_pair_only(c, cx));
                })),
                false,
                &theme,
            ));
        }
        let line = |d: AnyElement| div().px_4().py_3().border_t_1().border_color(theme.border).text_sm().child(d);
        if r.book.allow && r.gateway.is_none() {
            let go = Button::new("remote-to-settings").outline().small().label("去设置").on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |s, cx| {
                    s.page = Page::Settings;
                    cx.notify();
                })
            }));
            g = g.child(setting_row("还没有登录", Some("先在「设置」的「远程连接」里用 Microsoft 账号登录。".into()), go, false, &theme));
        } else if r.book.allow && !host_on {
            g = g.child(line(note("先打开上面的「允许其他设备控制这台电脑」。", &theme).into_any_element()));
        } else if r.book.allow {
            let address = format!("{SCHEME}{}", r.host.node);
            let copied = address.clone();
            let (online, text) = login_text(&r.host.login);
            let text = if online { "可以从外面连接".into() } else { text };
            g = g
                .child(line(status_item(if online { theme.success } else { theme.warning }, text).into_any_element()))
                .child(info_row(
                    "远程地址",
                    h_flex()
                        .gap_1()
                        .child(div().font_family(theme.mono_font_family.clone()).text_sm().child(address))
                        .child(
                            Button::new("remote-copy")
                                .icon(IconName::Copy)
                                .ghost()
                                .xsmall()
                                .tooltip("复制远程地址")
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))),
                        ),
                    false,
                    &theme,
                ));
        }
        let rows = self.paired_rows("viewer-remove", "可以控制这台电脑", &r.host.viewers, &theme, |s, p, cx| s.unpair_viewer(&p.key, cx), cx);
        let hint = if account && !r.book.pair_only {
            "配对过的设备。同一账号的设备移除后仍能连接；别的设备要重新配对"
        } else {
            "配对过的设备。移除后要重新配对才能再连接，正在进行的连接会断开"
        };
        Some(
            v_flex()
                .gap_2()
                .child(section("远程连接", &theme))
                .child(g.when(!rows.is_empty(), |g| g.child(line(note(hint, &theme).into_any_element()))).children(rows))
                .into_any_element(),
        )
    }

    fn pick_login(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("使用".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(file) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| this.state.update(cx, |s, cx| s.remote_login(&file, cx)));
        })
        .detach();
    }

    pub(super) fn save_node(&mut self, cx: &mut Context<Self>) {
        let typed = self.node_name.read(cx).value().to_string();
        self.node_error = self.state.update(cx, |s, cx| s.set_remote_node(&typed, cx)).err();
        self.editing_node = self.node_error.is_some();
        cx.notify();
    }

    /// 远程连接 on the 设置 page.
    pub(super) fn remote_settings_block(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let s = self.state.read(cx);
        if !s.remote.available {
            return None;
        }
        let (r, error, note, signing) = (s.remote.clone(), s.remote_error.clone(), s.remote_note.clone(), s.signing_in.is_some());
        let logged_in = r.gateway.is_some();
        let (title, desc) = match (&r.account, &r.gateway, error) {
            (_, _, Some(e)) => ("账号", e),
            _ if signing => ("账号", note.unwrap_or_default()),
            (Some(a), ..) => ("账号", format!("已登录 {}  ·  {}", a.who(), login_text(&r.login).1)),
            (None, Some(g), None) => ("自建网关", format!("网关 {g}  ·  {}", login_text(&r.login).1)),
            (None, None, None) if r.token_ended && note.is_none() => {
                ("账号", "以前用 FastPeer 登录配置的登录已停用，请改用 Microsoft 账号登录。登录后，同一账号下的电脑可以互相远程控制".into())
            }
            (None, None, None) => (
                "账号",
                note.unwrap_or_else(|| "没有登录。用 Microsoft 账号登录后，同一账号下的电脑可以互相远程控制。使用自建网关的，可以导入它的登录配置（client.json）".into()),
            ),
        };
        let sign_in = Button::new("remote-sign-in")
            .primary()
            .small()
            .label("使用 Microsoft 登录")
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.remote_sign_in(uulan_core::account::DEFAULT_PROVIDER, cx))));
        let pick = Button::new("remote-login")
            .ghost()
            .small()
            .label(if logged_in { "更换…" } else { "自建网关…" })
            .on_click(cx.listener(|this, _, _, cx| this.pick_login(cx)));
        let logout = Button::new("remote-logout")
            .ghost()
            .small()
            .label("退出登录")
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.remote_logout(cx))));
        let buttons = h_flex().gap_1();
        let buttons = if signing {
            buttons.child(
                Button::new("remote-sign-in-cancel")
                    .outline()
                    .small()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |s, cx| s.cancel_sign_in(cx)))),
            )
        } else if r.account.is_some() {
            buttons.child(logout)
        } else if logged_in {
            buttons.child(pick).child(logout)
        } else {
            buttons.child(sign_in).child(pick)
        };
        let node = r.book.node.clone();
        let fixed = r.account.is_some();
        let name_desc = match self.node_error {
            Some(why) => why,
            None if fixed => "别的设备用「fastpeer:」加这个名字连接本机。名字由账号登记，同一账号里不会重名",
            None => "别的设备用「fastpeer:」加这个名字连接本机。同一网关里不能重名；改名后，配对过的设备要用新地址重新配对",
        };
        let name_control: AnyElement = if fixed {
            div().font_family(theme.mono_font_family.clone()).text_sm().child(node.clone()).into_any_element()
        } else if self.editing_node {
            h_flex()
                .gap_1()
                .child(Input::new(&self.node_name).w(px(210.)))
                .child(Button::new("node-save").primary().small().label("保存").on_click(cx.listener(|this, _, _, cx| this.save_node(cx))))
                .child(Button::new("node-cancel").ghost().small().label("取消").on_click(cx.listener(|this, _, _, cx| {
                    (this.editing_node, this.node_error) = (false, None);
                    cx.notify();
                })))
                .into_any_element()
        } else {
            h_flex()
                .gap_2()
                .child(div().font_family(theme.mono_font_family.clone()).text_sm().child(node.clone()))
                .child(Button::new("node-edit").outline().small().label("改名").on_click(cx.listener(move |this, _, window, cx| {
                    this.node_name.update(cx, |i, cx| i.set_value(node.clone(), window, cx));
                    this.editing_node = true;
                    cx.notify();
                })))
                .into_any_element()
        };
        let rows = self.paired_rows("host-remove", "可以从这里控制的电脑；移除后再连接要重新配对", &r.book.hosts, &theme, |s, p, cx| s.unpair_host(&p.node, cx), cx);
        Some(
            v_flex()
                .gap_2()
                .child(section_with_hint("远程连接", "不在同一局域网时，经 FastPeer 网关连接（测试功能）", &theme))
                .child(
                    group(&theme)
                        .child(setting_row(title, Some(desc.into()), buttons, true, &theme))
                        .child(setting_row("本机的设备名", Some(name_desc.into()), name_control, false, &theme))
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}
