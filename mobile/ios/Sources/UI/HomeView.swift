import SwiftUI

/// 首页: the account and its computers, as on the desktop (crates/ui/src/view/home.rs).
struct HomeView: View {
    @ObservedObject var appState: AppState
    @ObservedObject var home: HomeModel
    /// Without an account, 局域网 is what is left.
    let toLan: () -> Void

    @State private var adding = false
    @State private var typed = ""
    @State private var wrongName: String?

    var body: some View {
        List {
            UpdateBannerSection(updates: appState.updates)
            if let why = home.state.unavailable {
                Text(why).foregroundStyle(.secondary)
            } else if home.state.account != nil {
                accountSection
                devicesSection
            } else if home.ready {
                signInSection
            }
        }
        .navigationTitle("首页")
        .toolbar {
            if home.state.account != nil {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        home.refresh(loud: true)
                    } label: {
                        if home.refreshing {
                            ProgressView()
                        } else {
                            Image(systemName: "arrow.clockwise")
                        }
                    }
                    .disabled(home.refreshing)
                    .accessibilityLabel("刷新设备")
                }
            }
        }
        .refreshable { home.refresh(loud: true) }
        .sheet(item: $home.sheet) { sheet in
            switch sheet {
            case .connect(let device, let why):
                MyDeviceSheet(appState: appState, home: home, device: device, why: why)
            case .pair(let pairing):
                PairSheet(home: home, pairing: pairing)
                    .interactiveDismissDisabled()
            }
        }
        .alert("添加设备", isPresented: $adding) {
            TextField("设备名", text: $typed)
                .keyboardType(.asciiCapable)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
            Button("取消", role: .cancel) {}
            Button("下一步") { wrongName = home.add(typed) }
        } message: {
            Text("同一账号的电脑会自动出现，不用添加。这里用来添加要先配对的电脑：输入它「本机」页上的设备名")
        }
        .alert("设备名不对", isPresented: Binding(get: { wrongName != nil }, set: { if !$0 { wrongName = nil } })) {
            Button("重新输入") { adding = true }
            Button("取消", role: .cancel) {}
        } message: {
            Text(wrongName ?? "")
        }
    }

    // MARK: - Nobody is signed in

    private var signInSection: some View {
        Section {
            VStack(spacing: 14) {
                Image(systemName: "laptopcomputer.and.iphone")
                    .font(.system(size: 44))
                    .foregroundStyle(Color.accentColor)
                    .accessibilityHidden(true)
                Text("登录后控制你的电脑")
                    .font(.title3.weight(.semibold))
                Text(home.signingIn
                    ? "在打开的页面里完成登录，会自动回到这里。"
                    : "同一账号下的电脑会自动出现在这里，点一下就能远程控制，不用在同一局域网，也不用记 IP。")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if let error = home.error {
                    Text(error)
                        .font(.subheadline)
                        .foregroundStyle(.red)
                        .multilineTextAlignment(.center)
                }
                if home.signingIn {
                    HStack(spacing: 12) {
                        ProgressView()
                        Button("取消") { home.cancelSignIn() }
                            .buttonStyle(.bordered)
                    }
                    .padding(.top, 4)
                } else {
                    Button { home.signIn() } label: {
                        Text("使用 Microsoft 登录")
                            .font(.body.weight(.semibold))
                            .frame(maxWidth: 320)
                            .padding(.vertical, 5)
                    }
                    .buttonStyle(.borderedProminent)
                    .padding(.top, 4)
                    Button("不登录，只连局域网里的电脑", action: toLan)
                        .buttonStyle(.borderless)
                        .font(.subheadline)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 18)
        }
    }

    // MARK: - The account

    private var accountSection: some View {
        Section {
            NavigationLink {
                AccountView(home: home)
            } label: {
                HStack(spacing: 12) {
                    let account = home.state.account
                    Text(account?.label.first.map { $0.uppercased() } ?? "?")
                        .font(.headline)
                        .foregroundStyle(Color.accentColor)
                        .frame(width: 40, height: 40)
                        .background(Color.accentColor.opacity(0.16), in: Circle())
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(account?.label ?? "")
                            .font(.body.weight(.semibold))
                            .lineLimit(1)
                            .truncationMode(.middle)
                        GatewayStatus(home: home)
                    }
                }
                .padding(.vertical, 3)
            }
        } footer: {
            if let error = home.error {
                Text(error).foregroundStyle(.red)
            }
        }
    }

    // MARK: - 我的设备

    private var devicesSection: some View {
        Section {
            if home.state.devices.isEmpty {
                VStack(alignment: .leading, spacing: 5) {
                    Text("账号里还没有别的电脑")
                    Text("在另一台电脑上用同一账号登录 FastRemote，再在它的首页打开「允许我的设备控制这台电脑」，它就会出现在这里。")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .padding(.vertical, 4)
            }
            ForEach(home.state.devices) { device in
                MyDeviceRow(
                    device: device,
                    go: appState.wasScreen(of: device.known) ? "当副屏" : "连接",
                    connect: { home.connect(device) },
                    open: { home.sheet = .connect(device, why: nil) },
                    trust: { home.trustNewKey(device) }
                )
            }
        } header: {
            AreaHeader(icon: "desktopcomputer", name: "我的设备", action: "添加设备") {
                typed = ""
                adding = true
            }
        }
    }
}

/// How it is with the gateway: a dot and words.
private struct GatewayStatus: View {
    @ObservedObject var home: HomeModel

    private var color: Color {
        if home.state.online { return .green }
        return home.state.running || home.state.failed ? .orange : .secondary
    }

    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(home.state.status)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
    }
}

/// A computer: 连接 connects, the rest of the row opens what there is to it.
private struct MyDeviceRow: View {
    let device: MyDevice
    let go: String
    let connect: () -> Void
    let open: () -> Void
    let trust: () -> Void

    private var sub: String {
        if device.newKey { return "设备密钥变了，需要确认" }
        let os = device.known.osLabel
        let other = device.hasName ? device.node : device.online == nil ? "经网关连接" : ""
        return [os, other].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private var offline: Bool { device.online == false }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 14) {
                Button(action: open) {
                    HStack(spacing: 14) {
                        Image(systemName: "display")
                            .font(.title3)
                            .foregroundStyle(offline ? Color.secondary : Color.accentColor)
                            .frame(width: 28)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(device.title)
                                .font(.body.weight(.medium))
                                .foregroundStyle(offline ? .secondary : .primary)
                            HStack(spacing: 6) {
                                if let online = device.online {
                                    Circle()
                                        .fill(online ? Color.green : Color.secondary.opacity(0.5))
                                        .frame(width: 7, height: 7)
                                    Text(online ? "在线" : "离线")
                                        .fixedSize()
                                }
                                Text(sub)
                                    .foregroundStyle(device.newKey ? Color.orange : .secondary)
                                    .truncationMode(.middle)
                            }
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                        }
                        .lineLimit(1)
                        Spacer(minLength: 0)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint("密码和更多选项")
                if !device.newKey {
                    Button(action: connect) {
                        Text(go)
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(Color.accentColor)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 6)
                            .background(Color.accentColor.opacity(0.14), in: Capsule())
                            .fixedSize()
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("\(go) \(device.title)")
                }
            }
            if device.newKey {
                VStack(alignment: .leading, spacing: 8) {
                    Text("它的设备密钥和你上次连接时不同。你在那台电脑上重装过 FastRemote 或系统，就可以信任；没有的话先别信任，可能有人在冒充它。")
                        .font(.subheadline)
                        .fixedSize(horizontal: false, vertical: true)
                    Button("信任新密钥", action: trust)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
                .padding(12)
                .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        }
        .padding(.vertical, 5)
    }
}

/// What to do with a computer, its password, and what is kept of it.
private struct MyDeviceSheet: View {
    @ObservedObject var appState: AppState
    @ObservedObject var home: HomeModel
    let device: MyDevice
    let why: String?
    @Environment(\.dismiss) private var dismiss

    @State private var password: String
    @State private var showPassword = false
    @State private var remember = true
    @State private var asScreen: Bool
    @FocusState private var typing: Bool

    init(appState: AppState, home: HomeModel, device: MyDevice, why: String?) {
        self.appState = appState
        self.home = home
        self.device = device
        self.why = why
        _password = State(initialValue: device.saved?.password ?? "")
        _asScreen = State(initialValue: appState.wasScreen(of: device.known))
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    UseChoice(asScreen: $asScreen, unavailable: nil)
                        .listRowInsets(EdgeInsets())
                        .listRowBackground(Color.clear)
                }
                Section {
                    HStack {
                        Group {
                            if showPassword {
                                TextField("密码", text: $password)
                            } else {
                                SecureField("密码", text: $password)
                            }
                        }
                        .focused($typing)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                        .submitLabel(.go)
                        .onSubmit(connect)
                        Button {
                            showPassword.toggle()
                        } label: {
                            Image(systemName: showPassword ? "eye.slash" : "eye").foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(showPassword ? "隐藏密码" : "显示密码")
                    }
                    Toggle("记住密码", isOn: $remember)
                } footer: {
                    if let why {
                        Text(why).foregroundStyle(.red)
                    } else {
                        Text("在那台电脑 FastRemote 的首页能看到「本机密码」")
                    }
                }
                if keeps {
                    Section {
                        if device.saved?.password.isEmpty == false {
                            Button("忘掉密码") {
                                password = ""
                                home.forgetPassword(device)
                                dismiss()
                            }
                        }
                        if device.paired {
                            Button("取消配对", role: .destructive) {
                                home.unpair(device.node)
                                dismiss()
                            }
                        }
                        if removable {
                            Button("从列表移除", role: .destructive) {
                                home.remove(device)
                                dismiss()
                            }
                        }
                    }
                }
            }
            .navigationTitle(device.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(asScreen ? "开始当副屏" : "连接", action: connect)
                        .disabled(password.isEmpty || device.newKey)
                }
            }
            .onAppear { typing = password.isEmpty }
        }
        .presentationDetents([.medium, .large])
    }

    private var removable: Bool { device.saved != nil && !device.paired && !device.mate }
    private var keeps: Bool { device.saved?.password.isEmpty == false || device.paired || removable }

    private func connect() {
        guard !password.isEmpty, !device.newKey else { return }
        home.connect(device, password: password, remember: remember, asScreen: asScreen)
    }
}

/// The first time with a computer that isn't of this account: the people at both ends compare a code.
private struct PairSheet: View {
    @ObservedObject var home: HomeModel
    let pairing: Pairing
    @State private var code = ""
    @FocusState private var typing: Bool

    var body: some View {
        NavigationStack {
            Form {
                switch pairing.step {
                case .calling:
                    waiting("正在联系那台电脑…")
                case .typeCode(let wrong):
                    Section {
                        TextField("6 位配对码", text: $code)
                            .font(.title2.monospacedDigit())
                            .keyboardType(.numberPad)
                            .focused($typing)
                            .onAppear { typing = true }
                    } footer: {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("那台电脑上的 FastRemote 会显示一个配对码，在这里输入它。")
                            if wrong > 0 {
                                Text("配对码不对，还能再试 \(max(HomeBridge.codeTries - wrong, 0)) 次")
                                    .foregroundStyle(.red)
                            }
                        }
                    }
                case .waiting:
                    waiting("配对码一致。请在那台电脑上点「允许」。")
                }
            }
            .navigationTitle("和「\(pairing.device.title)」配对")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { home.cancelPairing() }
                }
                if case .typeCode = pairing.step {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("确定") {
                            HomeBridge.typePairCode(code)
                            code = ""
                        }
                        .disabled(code.filter(\.isNumber).count < 6)
                    }
                }
            }
        }
        .presentationDetents([.medium])
    }

    private func waiting(_ text: String) -> some View {
        HStack(spacing: 12) {
            ProgressView()
            Text(text)
        }
    }
}

/// 远程连接: the account, this device's name, and the paired computers.
struct AccountView: View {
    @ObservedObject var home: HomeModel
    @State private var asking = false

    var body: some View {
        Form {
            if let account = home.state.account {
                Section {
                    LabeledContent("账号", value: account.label)
                    LabeledContent("登录方式", value: account.provider)
                    GatewayStatus(home: home)
                } header: {
                    Text("账号")
                }
                Section {
                    LabeledContent("本机的设备名") {
                        Text(home.state.node).font(.subheadline.monospaced()).textSelection(.enabled)
                    }
                } footer: {
                    Text("名字由账号登记，同一账号里不会重名")
                }
                if !home.state.paired.isEmpty {
                    Section {
                        ForEach(home.state.paired) { p in
                            HStack {
                                Text(p.name.isEmpty ? p.node : p.name)
                                Spacer()
                                Button("移除", role: .destructive) { home.unpair(p.node) }
                                    .buttonStyle(.borderless)
                            }
                        }
                    } header: {
                        Text("配对过的电脑")
                    } footer: {
                        Text("移除后再连接要重新配对")
                    }
                }
                Section {
                    Button(role: .destructive) { asking = true } label: {
                        HStack {
                            Text(home.signingOut ? "正在退出登录…" : "退出登录")
                            Spacer()
                            if home.signingOut { ProgressView() }
                        }
                    }
                    .disabled(home.signingOut)
                    .confirmationDialog("退出登录？", isPresented: $asking, titleVisibility: .visible) {
                        Button("退出登录", role: .destructive) { home.signOut() }
                    } message: {
                        Text("退出后，要重新登录才能连接账号里的电脑")
                    }
                } footer: {
                    if let error = home.error { Text(error).foregroundStyle(.red) }
                }
            } else if let why = home.state.unavailable {
                Text(why).foregroundStyle(.secondary)
            } else {
                Section {
                    Button(home.signingIn ? "取消登录" : "使用 Microsoft 登录") {
                        home.signingIn ? home.cancelSignIn() : home.signIn()
                    }
                } footer: {
                    if let error = home.error {
                        Text(error).foregroundStyle(.red)
                    } else {
                        Text("没有登录。用 Microsoft 账号登录后，可以远程控制同一账号下的电脑")
                    }
                }
            }
        }
        .navigationTitle("远程连接")
        .navigationBarTitleDisplayMode(.inline)
    }
}
