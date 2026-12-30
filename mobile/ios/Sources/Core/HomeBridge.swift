import Foundation
import UulanAppleCore
import UulanMobileFFI

/// 首页 as the core has it (fastremote_mobile.h, fastremote_home).
struct HomeState: Equatable, Decodable {
    struct Account: Equatable, Decodable {
        var label: String
        var provider: String
    }

    struct Paired: Equatable, Decodable, Identifiable {
        var node: String
        var name: String
        var id: String { node }
    }

    /// Why this build can't connect through the gateway.
    var unavailable: String?
    var account: Account?
    /// This device's name at the gateway.
    var node = ""
    var online = false
    var running = false
    var failed = false
    /// How it is with the gateway, in words.
    var status = ""
    var devices: [MyDevice] = []
    var paired: [Paired] = []
}

/// One of 我的设备: a computer reached through the gateway. The engine alone finds the way there, on
/// this network too.
struct MyDevice: Equatable, Decodable, Identifiable {
    var node: String
    /// Where to connect to: "fastpeer:NODE".
    var addr: String
    /// "": nobody gave it one.
    var name = ""
    var paired = false
    /// The account has it.
    var mate = false
    /// Logged in at the gateway: not that a connection to it succeeds. nil: not known.
    var online: Bool?
    /// It has another key than before: the person has to say that it is all right.
    var newKey = false
    var saved: SavedHostEntry?

    enum CodingKeys: String, CodingKey {
        case node, addr, name, paired, mate, online, saved
        case newKey = "new_key"
    }

    var id: String { node }
    var hasName: Bool { !name.isEmpty && name != node }
    var title: String { hasName ? name : node }
    /// The same for what asks about computers of 局域网.
    var known: KnownDevice { KnownDevice(addr: addr, name: name, os: saved?.os, saved: saved.map { [$0] } ?? []) }
}

extension SavedHostEntry {
    /// Reached through the gateway: one of 我的设备, and none of 局域网.
    var viaGateway: Bool { HomeBridge.isGateway(addr) }
}

enum PairStep: Equatable {
    case calling
    /// The other computer shows a code. How often it was typed wrong.
    case typeCode(wrong: Int)
    /// It was right: the person there has to allow it.
    case waiting
}

/// The core's functions for 首页. Those that wait for something say so: not from the main thread.
enum HomeBridge {
    static let scheme = "fastpeer:"
    static let codeTries = 3

    static func isGateway(_ addr: String) -> Bool { addr.lowercased().hasPrefix(scheme) }

    private static func take(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { uulan_free_string(p) }
        return String(cString: p)
    }

    /// Its folder stays out of backups: the key in it is this device's, and would be another's too.
    static func start(deviceName: String) {
        var dir = MobileBridge.dataDirectoryURL.appendingPathComponent("account", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? dir.setResourceValues(values)
        fastremote_init(dir.path, deviceName) { address, body, reply in
            guard let address, let body, let reply else { return }
            let (status, text) = HomeBridge.post(String(cString: address), String(cString: body))
            fastremote_http_answer(reply, status, text)
        }
    }

    private static let http: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.timeoutIntervalForRequest = 30
        c.timeoutIntervalForResource = 30
        c.httpAdditionalHeaders = ["User-Agent": "FastRemote"]
        return URLSession(configuration: c)
    }()

    /// Waits. Status 0: why there was no answer.
    private static func post(_ address: String, _ body: String) -> (UInt16, String) {
        guard let url = URL(string: address) else { return (0, "地址无效") }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data(body.utf8)
        let done = DispatchSemaphore(value: 0)
        var answer: (UInt16, String) = (0, "没有回答")
        http.dataTask(with: request) { data, response, error in
            if let response = response as? HTTPURLResponse {
                answer = (UInt16(clamping: response.statusCode), String(decoding: data ?? Data(), as: UTF8.self))
            } else if let error {
                answer = (0, error.localizedDescription)
            }
            done.signal()
        }.resume()
        done.wait()
        return answer
    }

    static func home(hosts: [SavedHostEntry]) -> HomeState? {
        guard let data = try? JSONEncoder().encode(hosts),
              let raw = take(fastremote_home(String(decoding: data, as: UTF8.self)))
        else { return nil }
        return try? JSONDecoder().decode(HomeState.self, from: Data(raw.utf8))
    }

    /// Waits. nil: signed in; "": given up; else why not. `open`: shows the page, from this thread.
    static func signIn(open: @escaping (URL) -> Void) -> String? {
        final class Box {
            let open: (URL) -> Void
            init(_ open: @escaping (URL) -> Void) { self.open = open }
        }
        let box = Box(open)
        return withExtendedLifetime(box) {
            take(fastremote_sign_in(Unmanaged.passUnretained(box).toOpaque()) { ctx, address in
                guard let ctx, let address, let url = URL(string: String(cString: address)) else { return }
                Unmanaged<Box>.fromOpaque(ctx).takeUnretainedValue().open(url)
            })
        }
    }

    static func cancelSignIn() { fastremote_sign_in_cancel() }
    /// Waits.
    static func signOut() -> String? { take(fastremote_sign_out()) }
    /// Waits: asks the login site which computers the account has.
    static func refresh() -> String? { take(fastremote_refresh()) }

    /// This build knows 设备码.
    static let hasCodes = fastremote_codes()

    static func warmUp(waitMs: UInt32 = 0) { fastremote_warm_up(waitMs) }
    static func rest() { fastremote_rest() }
    static func woke() { fastremote_woke() }

    /// The device of a name that was typed, or what is wrong with it.
    static func device(named typed: String) -> Result<MyDevice, ViewerError> {
        let raw = take(fastremote_node(typed)) ?? "{}"
        let o = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: String] ?? [:]
        guard let node = o["node"], let addr = o["addr"] else { return .failure(ViewerError(o["error"] ?? "设备名不对")) }
        return .success(MyDevice(node: node, addr: addr))
    }

    static func trustNewKey(_ node: String) -> String? { take(fastremote_trust_new_key(node)) }
    static func unpair(_ node: String) -> String? { take(fastremote_unpair(node)) }
    static func needsPairing(_ node: String) -> Bool { fastremote_needs_pairing(node) }

    /// Waits for the people at both ends. nil: paired; else why not. `onStep` comes from this thread.
    static func pair(_ node: String, onStep: @escaping (PairStep) -> Void) -> String? {
        final class Box {
            let onStep: (PairStep) -> Void
            init(_ onStep: @escaping (PairStep) -> Void) { self.onStep = onStep }
        }
        let box = Box(onStep)
        return withExtendedLifetime(box) {
            take(fastremote_pair(node, Unmanaged.passUnretained(box).toOpaque()) { ctx, step, wrong in
                guard let ctx else { return }
                let step: PairStep = switch Int(step) {
                case FASTREMOTE_PAIR_TYPE_CODE: .typeCode(wrong: Int(wrong))
                case FASTREMOTE_PAIR_WAITING: .waiting
                default: .calling
                }
                Unmanaged<Box>.fromOpaque(ctx).takeUnretainedValue().onStep(step)
            })
        }
    }

    static func typePairCode(_ code: String) { fastremote_pair_code(code) }
    static func cancelPairing() { fastremote_pair_cancel() }
}
