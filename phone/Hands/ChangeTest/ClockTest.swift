// TEST FIXTURE, not part of Pilot. Two screens, each with a label that shows the time and ticks every
// 0.5 s, plus a button to the other screen, to check that act binding survives moving content.
import UIKit

final class Page: UIViewController {
    let two: Bool; let clock = UILabel(); var timer: Timer?
    init(two: Bool) { self.two = two; super.init(nibName: nil, bundle: nil) }
    required init?(coder: NSCoder) { fatalError() }
    override func viewDidLoad() {
        overrideUserInterfaceStyle = .light; view.backgroundColor = .white
        title = two ? "Page two" : "Page one"
        clock.frame = CGRect(x: 20, y: 140, width: 360, height: 40); view.addSubview(clock)
        let b = UIButton(type: .system, primaryAction: UIAction(title: two ? "Back" : "Next") { [unowned self] _ in
            if self.two { self.navigationController?.popViewController(animated: false) }
            else { self.navigationController?.pushViewController(Page(two: true), animated: false) } })
        b.frame = CGRect(x: 20, y: 200, width: 200, height: 44); view.addSubview(b)
        let c = UIButton(type: .system, primaryAction: UIAction(title: "Mark") { _ in }); c.frame = CGRect(x: 20, y: 260, width: 200, height: 44); view.addSubview(c)
        if !two {
            // Test-fixture fields for proving secure_field_blocked and untruncated read_value live in Simulator.
            let secret = UITextField(frame: CGRect(x: 20, y: 320, width: 280, height: 36))
            secret.isSecureTextEntry = true
            secret.placeholder = "Test Password"
            secret.accessibilityLabel = "Test Password"
            secret.text = "fixture-passphrase-never-return"
            view.addSubview(secret)
            let note = UITextField(frame: CGRect(x: 20, y: 368, width: 340, height: 36))
            note.placeholder = "Long Note"
            note.accessibilityLabel = "Long Note"
            note.clearButtonMode = .whileEditing
            note.text = "Untruncated value check: 0123456789 alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november"
            view.addSubview(note)
        }
        tick(); timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in self?.tick() }
    }
    func tick() { let f = DateFormatter(); f.dateFormat = "HH:mm:ss.S"; clock.text = (two ? "Time two " : "Time one ") + f.string(from: Date()) }
}
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let ws = scene as? UIWindowScene else { return }
        window = UIWindow(windowScene: ws); window?.rootViewController = UINavigationController(rootViewController: Page(two: false)); window?.makeKeyAndVisible()
    }
}
@main final class App: UIResponder, UIApplicationDelegate {}
