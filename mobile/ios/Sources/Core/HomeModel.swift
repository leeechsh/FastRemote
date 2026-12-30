import AuthenticationServices
import Network
import SwiftUI
import UIKit

/// Pairing with a computer to control; it is connected to right after.
struct Pairing: Equatable {
    let id: Int
    let device: MyDevice
    var step: PairStep
}

/// What is shown on top of 首页.
enum HomeSheet: Identifiable {
    /// `why`: what the last connection to it came to.
    case connect(MyDevice, why: String?)
    case pair(Pairing)

    var id: String {
        switch self {
        case .connect(let d, _): return "connect \(d.node)"
        case .pair(let p): return "pair \(p.id)"
        }
    }
}

/// 首页: the account, its computers, and connecting to them through the gateway.
@MainActor
final class HomeModel: ObservableObject {
    @Published private(set) var state = HomeState()
    /// The first look is done: before it, nobody knows whether someone is signed in.
    @Published private(set) var ready = false
    @Published private(set) var signingIn = false
    @Published private(set) var signingOut = false
    /// The person asked for the computers anew. (Asked now and then anyway, without showing it.)
    @Published private(set) var refreshing = false
    @Published var error: String?
    @Published var sheet: HomeSheet?

    private weak var app: AppState?
    /// The engine's coming and going, one after the other.
    private let work = DispatchQueue(label: "home.engine", qos: .userInitiated)
    private let reader = DispatchQueue(label: "home.state", qos: .userInitiated)
    private var timer: Timer?
    private var askedMates: Date?
    private var asking = false
    private var web: WebSignIn?
    private var pairings = 0
    private var observers: [NSObjectProtocol] = []
    private var background = UIBackgroundTaskIdentifier.invalid
    private var inBackground = false
    private let network = NWPathMonitor()
    private var place: String?
    private var lastPlace: String?
    /// Where the engine was started. nil: not known yet.
    private var engineAt: String?

    /// How often the login site is asked again which computers the account has and
    /// which are online.
    private static let matesAgain: TimeInterval = 15
    /// How long the engine goes on in the background: iOS gives about 30 s. Pulling down the
    /// notifications counts as background too, and nobody wants to connect anew after that.
    private static let staysAwake: TimeInterval = 25
    /// The other computer's answer to a wrong password starts with this (uulan_core::session).
    private static let wrongPassword = "密码不对"

    func start(app: AppState) {
        self.app = app
        HomeBridge.start(deviceName: UIDevice.current.name)
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.fallAsleep() }
            },
            center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.wakeUp() }
            },
        ]
        network.pathUpdateHandler = { [weak self] path in
            let place = Self.place(of: path)
            MainActor.assumeIsolated { self?.place = place }
        }
        network.start(queue: .main)
        look()
        warmUp()
        watch()
    }

    // MARK: - What is shown

    private func watch() {
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.app?.activeSession == nil else { return }
                self.look()
                self.followNetwork()
            }
        }
    }

    /// Reads it again (files and the engine's state: quick, but not for the main thread).
    func look() {
        let hosts = app?.config.hosts ?? []
        reader.async { [weak self] in
            guard let now = HomeBridge.home(hosts: hosts) else { return }
            DispatchQueue.main.async {
                guard let self else { return }
                if now != self.state { self.state = now }
                if !self.ready { self.ready = true }
                let due = self.askedMates.map { Date().timeIntervalSince($0) >= Self.matesAgain } ?? true
                if now.account != nil, due, !self.inBackground { self.refresh() }
            }
        }
    }

    /// Asks the login site for the account's computers. `loud`: the person wants to know if it fails.
    func refresh(loud: Bool = false) {
        guard state.account != nil else { return }
        if loud {
            refreshing = true
            warmUp()
        }
        guard !asking else { return }
        askedMates = Date()
        asking = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let why = HomeBridge.refresh()
            DispatchQueue.main.async {
                guard let self else { return }
                self.asking = false
                if self.refreshing { self.error = why }
                self.refreshing = false
                self.look()
            }
        }
    }

    // MARK: - Asleep and awake

    private func warmUp() {
        work.async { [weak self] in
            HomeBridge.warmUp()
            DispatchQueue.main.async { self?.look() }
        }
    }

    private func fallAsleep() {
        inBackground = true
        timer?.invalidate()
        endBackground()
        background = UIApplication.shared.beginBackgroundTask(withName: "engine") { [weak self] in
            // Out of time: at once.
            MainActor.assumeIsolated {
                guard let self else { return }
                self.engineAt = nil
                self.work.sync { HomeBridge.rest() }
                self.endBackground()
            }
        }
        let task = background
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.staysAwake) { [weak self] in
            guard let self, self.inBackground, self.background == task else { return }
            self.engineAt = nil
            self.work.async {
                HomeBridge.rest()
                // (A session hears of its end, and will be taken up again.)
                DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
                    if self.background == task { self.endBackground() }
                }
            }
        }
    }

    private func endBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    private func wakeUp() {
        inBackground = false
        endBackground()
        HomeBridge.woke()
        watch()
        warmUp()
    }

    /// On another network the engine starts anew. A session is left to find its own way; this follows
    /// when it is over. Called every second: a network counts once it stays.
    private func followNetwork() {
        guard let place, place == lastPlace else {
            lastPlace = place
            return
        }
        guard engineAt != place, state.running else { return }
        if engineAt != nil {
            guard pairing == nil, let app, app.activeSession == nil, !app.isConnecting else { return }
            work.async { HomeBridge.rest() }
            warmUp()
        }
        engineAt = place
    }

    /// Which network this is. The system tells of much else that changes (its cost, IPv6 coming and
    /// going, cells), which is no reason to start anew. nil: none.
    nonisolated private static func place(of path: NWPath) -> String? {
        guard path.status == .satisfied, let card = path.availableInterfaces.first else { return nil }
        if card.type == .cellular { return "cellular" }
        let routers = path.gateways.compactMap { gateway -> String? in
            guard case .hostPort(.ipv4(let address), _) = gateway else { return nil }
            return "\(address)"
        }
        return ([card.name] + routers.sorted()).joined(separator: " ")
    }

    // MARK: - The account

    func signIn() {
        guard !signingIn else { return }
        signingIn = true
        error = nil
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let why = HomeBridge.signIn { url in
                DispatchQueue.main.async {
                    guard let self, self.signingIn else { return }
                    self.web = WebSignIn(url) { problem in
                        // The person closed the page.
                        self.error = problem
                        HomeBridge.cancelSignIn()
                    }
                }
            }
            DispatchQueue.main.async {
                guard let self else { return }
                self.web?.close()
                self.web = nil
                self.signingIn = false
                if let why, !why.isEmpty { self.error = why }
                self.askedMates = nil
                self.look()
                if why == nil { self.warmUp() }
            }
        }
    }

    func cancelSignIn() { HomeBridge.cancelSignIn() }

    func signOut() {
        guard !signingOut else { return }
        signingOut = true
        error = nil
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let why = HomeBridge.signOut()
            DispatchQueue.main.async {
                guard let self else { return }
                self.signingOut = false
                self.error = why
                self.look()
            }
        }
    }

    // MARK: - Devices

    /// 连接: at once with the password it was connected with before, or asks for it.
    func connect(_ device: MyDevice) {
        guard let saved = device.saved, !saved.password.isEmpty else {
            sheet = .connect(device, why: nil)
            return
        }
        connect(device, password: saved.password, remember: true, asScreen: app?.wasScreen(of: device.known) ?? false)
    }

    func connect(_ device: MyDevice, password: String, remember: Bool, asScreen: Bool) {
        sheet = nil
        reader.async { [weak self] in
            let pair = HomeBridge.needsPairing(device.node)
            DispatchQueue.main.async {
                guard let self else { return }
                let go = { [weak self] in
                    guard let app = self?.app else { return }
                    app.connect(
                        rawAddress: device.addr,
                        password: password,
                        displayId: device.saved?.displayId ?? 0,
                        rememberPassword: remember,
                        secondScreen: asScreen ? app.usualSecondScreen : nil
                    )
                }
                if pair { self.pair(device, then: go) } else { go() }
            }
        }
    }

    /// A connection to `addr` failed. True: 首页 shows it.
    func failed(addr: String, why: String) -> Bool {
        look()
        guard why.hasPrefix(Self.wrongPassword), let device = state.devices.first(where: { $0.addr == addr }) else { return false }
        sheet = .connect(device, why: why)
        return true
    }

    /// A name that was typed: a device like the others once it was connected to. Returns what is wrong with it.
    func add(_ typed: String) -> String? {
        switch HomeBridge.device(named: typed) {
        case .failure(let e): return "\(e)"
        case .success(let d):
            sheet = .connect(state.devices.first { $0.node == d.node } ?? d, why: nil)
            return nil
        }
    }

    func trustNewKey(_ device: MyDevice) {
        error = HomeBridge.trustNewKey(device.node)
        look()
    }

    func unpair(_ node: String) {
        error = HomeBridge.unpair(node)
        look()
    }

    /// The next connection asks for it again.
    func forgetPassword(_ device: MyDevice) {
        guard let app else { return }
        for i in app.config.hosts.indices where app.config.hosts[i].addr == device.addr { app.config.hosts[i].password = "" }
        app.saveConfig()
        look()
    }

    func remove(_ device: MyDevice) {
        app?.forget(device.known)
        look()
    }

    // MARK: - Pairing

    var pairing: Pairing? {
        if case .pair(let p) = sheet { return p }
        return nil
    }

    private func pair(_ device: MyDevice, then connect: @escaping () -> Void) {
        pairings += 1
        let id = pairings
        sheet = .pair(Pairing(id: id, device: device, step: .calling))
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let why = HomeBridge.pair(device.node) { step in
                DispatchQueue.main.async {
                    guard let self, self.pairing?.id == id else { return }
                    self.sheet = .pair(Pairing(id: id, device: device, step: step))
                }
            }
            DispatchQueue.main.async {
                // Given up: the person knows.
                guard let self, self.pairing?.id == id else { return }
                self.sheet = nil
                self.look()
                if let why { self.app?.connectError = why } else { connect() }
            }
        }
    }

    func cancelPairing() {
        sheet = nil
        HomeBridge.cancelPairing()
    }
}

/// The login page, in the system's own window for that: this app doesn't see what is typed there. The
/// page goes back to the core by itself, on this device; then this is closed.
@MainActor
private final class WebSignIn: NSObject, ASWebAuthenticationPresentationContextProviding {
    private var session: ASWebAuthenticationSession?

    init(_ url: URL, ended: @escaping @MainActor (_ problem: String?) -> Void) {
        super.init()
        let s = ASWebAuthenticationSession(url: url, callbackURLScheme: nil) { [weak self] _, error in
            DispatchQueue.main.async {
                // (Closed by `close`: all is said.)
                guard let self, self.session != nil else { return }
                self.session = nil
                let given = (error as? ASWebAuthenticationSessionError)?.code == .canceledLogin
                ended(given ? nil : error?.localizedDescription)
            }
        }
        s.presentationContextProvider = self
        session = s
        if !s.start() {
            session = nil
            DispatchQueue.main.async { ended("无法打开登录页面") }
        }
    }

    func close() {
        let s = session
        session = nil
        s?.cancel()
    }

    nonisolated func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        MainActor.assumeIsolated {
            let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            let windows = scenes.flatMap(\.windows)
            return windows.first(where: \.isKeyWindow) ?? windows.first ?? ASPresentationAnchor()
        }
    }
}
