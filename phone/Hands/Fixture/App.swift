import SwiftUI

// Test fixture for Hands. Every gesture writes its name into the line at the top,
// so a second read of the screen proves what arrived.

final class Log: ObservableObject {
    @Published var last = "nothing"
    @Published var count = 0
    func say(_ what: String) {
        count += 1
        last = what
    }
}

@main
struct GestureFixtureApp: App {
    @StateObject private var log = Log()
    var body: some Scene {
        WindowGroup { NavigationStack { Pad() }.environmentObject(log) }
    }
}

struct Status: View {
    @EnvironmentObject var log: Log
    var body: some View {
        Text("got \(log.last) #\(log.count)").font(.headline).frame(maxWidth: .infinity).padding(6)
    }
}

struct Pad: View {
    @EnvironmentObject var log: Log
    @State private var text = ""
    @State private var chip = CGSize.zero

    private func area(_ name: String, _ tint: Color) -> some View {
        Text(name).frame(maxWidth: .infinity, minHeight: 90).background(tint.opacity(0.25))
            .contentShape(Rectangle()).accessibilityAddTraits(.isButton)
    }

    var body: some View {
        VStack(spacing: 10) {
            Status()
            HStack {
                area("Single", .blue).onTapGesture { log.say("tap") }
                area("Twice", .green).onTapGesture(count: 2) { log.say("double tap") }
                // Longer than a usual long press, so only the second try reaches it.
                area("Hold", .orange).onLongPressGesture(minimumDuration: 1.4) { log.say("long press") }
            }
            TwoFingers { log.say($0) }
                .frame(maxWidth: .infinity, minHeight: 200)
            Text("Drag me").padding(14).background(.yellow.opacity(0.5)).offset(chip)
                .gesture(DragGesture(minimumDistance: 10)
                    .onChanged { chip = $0.translation }
                    .onEnded { log.say("drag \(Int($0.translation.width)),\(Int($0.translation.height))") })
            TextField("Type here", text: $text)
                .textFieldStyle(.roundedBorder).autocorrectionDisabled().textInputAutocapitalization(.never)
            NavigationLink("Rows") { Rows() }
            NavigationLink("Pages") { Pages() }
            NavigationLink("Proofs") { Proofs() }
            NavigationLink("Notes") { NoteList() }
            Text("Dead area").frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .padding(.horizontal)
    }
}

struct Rows: View {
    @EnvironmentObject var log: Log
    var body: some View {
        VStack(spacing: 0) {
            Status()
            List(1...60, id: \.self) { n in
                Text("Row \(n)")
                    .swipeActions(edge: .trailing) { Button("Archive") { log.say("archive \(n)") } }
            }
            .refreshable { log.say("refresh") }
        }
    }
}

// No buttons at all: only a swipe moves on.
struct Pages: View {
    @State private var page = 1
    var body: some View {
        VStack {
            Status()
            TabView(selection: $page) {
                ForEach(1...3, id: \.self) { n in
                    Text("Page \(n) of 3").font(.largeTitle).frame(maxWidth: .infinity, maxHeight: .infinity).tag(n)
                }
            }
            .tabViewStyle(.page(indexDisplayMode: .never))
        }
    }
}

// Results that come late, a toast that is gone in a second, and something that cannot be undone.
struct Proofs: View {
    @State private var notes = ["Groceries", "Passport"]
    @State private var toast = false
    @State private var state = "Idle"

    private func later(_ seconds: Double, _ work: @escaping () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    var body: some View {
        VStack(spacing: 14) {
            Status()
            Button("Save") {
                later(0.2) { toast = true }
                later(1.2) { toast = false }
            }
            Button("Load") {
                state = "Loading items"
                later(3) { state = "3 items ready" }
            }
            Text(state)
            ForEach(notes, id: \.self) { note in
                Button("Delete \(note)", role: .destructive) { notes.removeAll { $0 == note } }
            }
            Spacer()
        }
        .overlay(alignment: .bottom) {
            if toast {
                Text("Saved to library").padding(12).background(.green.opacity(0.3), in: Capsule()).padding(.bottom, 30)
            }
        }
    }
}

// UIKit's own recognizers, as most apps use. They run together and report what they measured.
struct TwoFingers: UIViewRepresentable {
    let say: (String) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(say) }

    func makeUIView(context: Context) -> UIView {
        let view = UILabel()
        view.text = "Two fingers"
        view.textAlignment = .center
        view.backgroundColor = .systemPurple.withAlphaComponent(0.25)
        view.isUserInteractionEnabled = true
        view.isAccessibilityElement = true
        view.accessibilityLabel = "Two fingers"
        view.accessibilityTraits = .button
        let pinch = UIPinchGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.pinch(_:)))
        let turn = UIRotationGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.turn(_:)))
        for gesture in [pinch, turn] as [UIGestureRecognizer] {
            gesture.delegate = context.coordinator
            view.addGestureRecognizer(gesture)
        }
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        let say: (String) -> Void
        init(_ say: @escaping (String) -> Void) { self.say = say }

        func gestureRecognizer(_ a: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith b: UIGestureRecognizer) -> Bool { true }

        @objc func pinch(_ g: UIPinchGestureRecognizer) {
            // A turn also reports a scale of about 1; that is not a pinch.
            if g.state == .ended, abs(g.scale - 1) > 0.2 {
                say(String(format: "pinch %@ %.2f", g.scale > 1 ? "out" : "in", g.scale))
            }
        }

        @objc func turn(_ g: UIRotationGestureRecognizer) {
            let degrees = Int(g.rotation * 180 / .pi)
            if g.state == .ended, abs(degrees) > 20 { say("rotate \(degrees > 0 ? "right" : "left") \(degrees)") }
        }
    }
}

/// The two places a note is written from, neither with the keyboard up: a list with a search
/// box beside its New button, and a page that is open but not being edited.
struct NoteList: View {
    @State private var query = ""
    var body: some View {
        List {
            NavigationLink("Shopping") { Note(text: "milk") }
        }
        .navigationTitle("Notes")
        .searchable(text: $query)
        .toolbar { NavigationLink { Note(text: "") } label: { Label("New note", systemImage: "square.and.pencil") } }
    }
}

struct Note: View {
    @State var text: String
    var body: some View { TextEditor(text: $text).padding() }
}
