import CoreImage.CIFilterBuiltins
import SwiftUI
import TectrCore
import TectrDesign

/// One net: its members, letting a new device in, and leaving.
struct NetView: View {
    @Environment(Store.self) private var store
    @Environment(\.dismiss) private var dismiss
    let netID: Net.ID
    @State private var removing: NetMember?
    @State private var leaving = false

    var body: some View {
        if let net = store.nets.first(where: { $0.id == netID }) {
            List {
                Section {
                    ForEach(net.members) { member in
                        row(member)
                            .swipeActions {
                                if !member.isThisPhone {
                                    Button("Remove", systemImage: "trash", role: .destructive) { removing = member }
                                }
                            }
                            .contextMenu {
                                if !member.isThisPhone {
                                    Button("Remove from the net", systemImage: "trash", role: .destructive) { removing = member }
                                }
                            }
                    }
                } footer: {
                    Text("Every member reaches every member's daemon, inside the tailnet \(net.domain)")
                }
                Section {
                    NavigationLink { AddToNetView(netID: netID) } label: {
                        Label("Add a device", systemImage: "plus")
                    }
                }
                Section {
                    Button("Leave this net", role: .destructive) { leaving = true }
                }
            }
            .navigationTitle(net.domain)
            .confirmationDialog(
                "Remove \(removing?.name ?? "device")?",
                isPresented: Binding { removing != nil } set: { if !$0 { removing = nil } },
                titleVisibility: .visible,
                presenting: removing
            ) { member in
                Button("Remove", role: .destructive) {
                    Task { await store.remove(member.id, from: netID) }
                }
            } message: { _ in
                Text("It's disconnected, and comes back only by joining again")
            }
            .confirmationDialog("Leave the net?", isPresented: $leaving, titleVisibility: .visible) {
                Button("Leave", role: .destructive) {
                    Task {
                        await store.leave(netID)
                        dismiss()
                    }
                }
            } message: {
                Text("This phone stops reaching the net's devices, and comes back only by joining again")
            }
        }
    }

    @ViewBuilder private func row(_ member: NetMember) -> some View {
        if member.isThisPhone {
            LabeledContent(member.name, value: "This phone")
        } else if let device = store.device(member.deviceID) {
            HStack(spacing: Tokens.Space.md) {
                OnlineDot(online: device.online)
                Text(member.name)
                Spacer()
                if !device.online, let problem = device.problem {
                    Text(problem).font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
                }
            }
        } else {
            LabeledContent(member.name, value: member.deviceID == nil ? "No daemon" : "Not reached yet")
        }
    }
}

/// Shows a code from one of the net's daemons, as a QR code and as text, and a new one each
/// time it runs out. Once a device asks, the digits it shows are typed here to let it in.
/// Leaving stops the code and turns away every device still waiting.
struct AddToNetView: View {
    @Environment(Store.self) private var store
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    let netID: Net.ID
    @State private var shown: (deviceID: Device.ID, code: String, expires: Date)?
    @State private var digits = ""
    @State private var adding = false

    var body: some View {
        let waiting = shown.flatMap { store.device($0.deviceID) }?.joinRequests ?? []
        Form {
            if let shown {
                if waiting.isEmpty {
                    Section {
                        QRCode(text: shown.code)
                            .frame(maxWidth: 240)
                            .frame(maxWidth: .infinity)
                        Text(shown.code)
                            .font(Tokens.Text.codeBody)
                            .textSelection(.enabled)
                        ShareLink(item: shown.code)
                    } footer: {
                        TimelineView(.periodic(from: .now, by: 1)) { context in
                            Text("Works for \(Self.left(until: shown.expires, now: context.date)). On the other device, join a net with it")
                        }
                    }
                } else {
                    Section {
                        TextField("000 000", text: $digits)
                            .font(Tokens.Text.title)
                            .monospacedDigit()
                            .keyboardType(.numberPad)
                            .onSubmit(confirm)
                    } footer: {
                        Text(waiting.count > 1
                            ? "\(waiting.count) devices are waiting, so someone else has the code"
                            : "Type the digits \(waiting[0]) shows")
                    }
                }
            } else {
                ProgressView().frame(maxWidth: .infinity)
            }
        }
        .navigationTitle("Add a device")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if !waiting.isEmpty {
                    if adding {
                        ProgressView()
                    } else {
                        Button("Add", systemImage: "checkmark", role: .confirm, action: confirm)
                            .disabled(digits.filter(\.isNumber).count != 6)
                    }
                }
            }
        }
        .task(id: shown?.expires) {
            // Devices already waiting keep waiting while the code renews.
            let wait = shown.map { $0.expires.timeIntervalSinceNow } ?? 0
            if wait > 0 { try? await Task.sleep(for: .seconds(wait)) }
            guard !Task.isCancelled else { return }
            if let next = await store.startAddingDevice(to: netID) { shown = next } else { dismiss() }
        }
        .onDisappear {
            if let shown { store.stopAddingDevice(on: shown.deviceID) }
        }
    }

    private func confirm() {
        guard let shown, !adding else { return }
        adding = true
        Task {
            if let name = await store.confirmDevice(digits: digits, on: shown.deviceID) {
                toasts.show("Added \(name)")
                dismiss()
            }
            adding = false
        }
    }

    private static func left(until expires: Date, now: Date) -> String {
        let seconds = max(Int(expires.timeIntervalSince(now).rounded(.up)), 0)
        return String(format: "%d:%02d", seconds / 60, seconds % 60)
    }
}

/// Joins a net by the code one of its devices shows, scanned or pasted, then shows the digits
/// to type on a device in the net until they are.
struct JoinNetView: View {
    @Environment(Store.self) private var store
    @Environment(Toasts.self) private var toasts
    @Environment(\.dismiss) private var dismiss
    @State private var code = ""
    @State private var failure: String?
    @State private var joining = false
    @State private var scanning = false
    @State private var asked: PendingJoin?

    var body: some View {
        Form {
            if let asked {
                Section {
                    Text(Self.spaced(asked.digits))
                        .font(Tokens.Text.title)
                        .monospacedDigit()
                        .frame(maxWidth: .infinity)
                        .textSelection(.enabled)
                } footer: {
                    Text("Type these on a device in the net, like \(asked.machineName)")
                }
            } else {
                codeForm
            }
        }
        .navigationTitle("Join a net")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                if joining {
                    ProgressView()
                } else {
                    Button("Join", systemImage: "checkmark", role: .confirm, action: join)
                        .disabled(code.isEmpty)
                }
            }
        }
        // Leaving stops the join, so the device stops waiting on this phone.
        .onDisappear { asked?.stop() }
        .fullScreenCover(isPresented: $scanning) {
            CodeScanner { found in
                code = found
                scanning = false
                join()
            }
            .ignoresSafeArea()
            .overlay(alignment: .topTrailing) {
                Button("Cancel", systemImage: "xmark") { scanning = false }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .padding()
            }
        }
    }

    @ViewBuilder private var codeForm: some View {
        if CodeScanner.isAvailable {
            Section {
                Button("Scan the code", systemImage: "qrcode.viewfinder") { scanning = true }
            } footer: {
                Text("Point the camera at the code a device in the net shows")
            }
        }
        Section {
            TextField("tectr:...", text: $code)
                .font(Tokens.Text.codeBody)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .onSubmit(join)
            .disabled(joining)
            // The system's paste button doesn't ask for clipboard access.
            PasteButton(payloadType: String.self) { strings in
                code = strings.first ?? code
            }
        } header: {
            Text("Code")
        } footer: {
            if let failure {
                Text(failure).foregroundStyle(.statusFailed)
            } else {
                Text("On a device in the net, add a device. The phone has to be on the net's tailnet")
            }
        }
    }

    private func join() {
        guard !joining else { return }
        joining = true
        failure = nil
        Task {
            do {
                if let pending = try await store.join(code: code) {
                    asked = pending
                    try await store.finishJoin(pending)
                    toasts.show("Joined the net")
                    dismiss()
                }
            } catch {
                failure = error.localizedDescription
            }
            asked = nil
            joining = false
        }
    }

    /// `482913` as `482 913`, which is easier to read off one screen and type on another.
    private static func spaced(_ digits: String) -> String {
        let middle = digits.index(digits.startIndex, offsetBy: digits.count / 2)
        return "\(digits[..<middle]) \(digits[middle...])"
    }
}

/// A code another device's camera reads. Its modules stay sharp at any size.
struct QRCode: View {
    let text: String

    var body: some View {
        if let image = Self.image(text) {
            Image(uiImage: image)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .accessibilityLabel("Join code as a QR code")
        }
    }

    private static func image(_ text: String) -> UIImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage,
              let image = CIContext().createCGImage(output, from: output.extent) else { return nil }
        return UIImage(cgImage: image)
    }
}
