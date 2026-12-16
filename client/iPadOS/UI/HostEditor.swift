import SwiftUI

/// Add or edit a host. Address is a Tailscale IP or MagicDNS name, or a LAN address, optionally `:port`.
struct HostEditor: View {
    @Environment(HostLibrary.self) private var library
    @Environment(\.dismiss) private var dismiss
    @State var host: Host
    let isNew: Bool
    @State private var test: TestState = .idle
    @State private var confirmRemove = false
    @FocusState private var focus: Field?

    enum Field { case name, address }
    enum TestState: Equatable {
        case idle, testing
        case ok(ms: Double, name: String?)
        case failed
    }

    private var trimmedAddress: String { host.address.trimmingCharacters(in: .whitespaces) }
    private var valid: Bool { !trimmedAddress.isEmpty }

    var body: some View {
        NavigationStack {
            Form {
                Section { preview }
                    .listRowBackground(Color.clear)
                    .listRowInsets(EdgeInsets())

                Section {
                    TextField("Name", text: $host.name, prompt: Text("Studio PC"))
                        .focused($focus, equals: .name)
                        .submitLabel(.next)
                        .onSubmit { focus = .address }
                    TextField("Address", text: $host.address, prompt: Text("100.x.y.z or my-pc"))
                        .focused($focus, equals: .address)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.body.monospaced())
                        .submitLabel(.done)
                    Picker("System", selection: $host.os) {
                        Text("Windows").tag(Host.OS.windows)
                        Text("macOS").tag(Host.OS.macOS)
                    }
                    .pickerStyle(.segmented)
                    .listRowSeparator(.hidden, edges: .bottom)
                    testRow
                } header: {
                    Text("Computer")
                } footer: {
                    Text("A Tailscale IP or name, or a local IPv4/IPv6 address. Port 9777 unless you add one. Aether learns the PC's other addresses once it connects.")
                }

                Section {
                    Picker("Resolution", selection: $host.resolution.animation(.smooth)) {
                        ForEach(StreamResolution.allCases) { Text($0.title).tag($0) }
                    }
                    if host.resolution == .custom {
                        HStack {
                            TextField("Width", value: $host.customWidth, format: .number.grouping(.never))
                            Text("×").foregroundStyle(.secondary)
                            TextField("Height", value: $host.customHeight, format: .number.grouping(.never))
                        }
                        .keyboardType(.numberPad)
                        .font(.body.monospacedDigit())
                        .transition(.opacity.combined(with: .move(edge: .top)))
                    }
                    LabeledContent("Stream") {
                        Text(streamSummary)
                            .monospacedDigit()
                            .contentTransition(.numericText())
                            .animation(.smooth, value: streamSummary)
                    }
                    if refreshRates.count > 1 {
                        Picker("Refresh Rate", selection: $host.refreshHz) {
                            ForEach(refreshRates, id: \.self) { Text("\($0) Hz").tag($0) }
                        }
                    }
                    Toggle("Turn Off PC Monitors", isOn: $host.monitorsOff)
                        .disabled(host.resolution == .mirror)
                } header: {
                    Text("Display")
                } footer: {
                    Text("Match \(Device.noun) gives the PC a display of its own at this \(Device.noun)'s exact resolution\(Device.isPhone ? ", held sideways," : "") and refresh rate. Needs the host running as administrator.")
                }

                Section {
                    Toggle("⌘ Acts as Ctrl", isOn: $host.swapCommandControl)
                } header: {
                    Text("Keyboard")
                } footer: {
                    Text("With a hardware keyboard, ⌘C, ⌘V and ⌘Z work as on the \(Device.noun); Control becomes the Windows key.")
                }

                if !isNew {
                    Section {
                        Button("Remove Host", role: .destructive) { confirmRemove = true }
                            .frame(maxWidth: .infinity)
                    }
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle(isNew ? "Add Host" : "Edit Host")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", role: .cancel) { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save", role: .confirm, action: save).disabled(!valid)
                }
            }
            .confirmationDialog("Remove \(host.name)?", isPresented: $confirmRemove, titleVisibility: .visible) {
                Button("Remove", role: .destructive) {
                    library.remove(host.id)
                    dismiss()
                }
            }
            .onAppear { if isNew { focus = .name } }
            .onChange(of: host.address) { test = .idle }
            .sensoryFeedback(trigger: test) { _, new in
                switch new {
                case .ok: .success
                case .failed: .error
                default: nil
                }
            }
        }
        .presentationDetents([.large])
        .presentationCornerRadius(Device.isPhone ? nil : 32)
    }

    /// The card this host will get, updating as you type.
    private var preview: some View {
        let palette = HostPalette(seed: host.id)
        return ZStack(alignment: .bottomLeading) {
            HostMesh(palette: palette)
            Image(systemName: host.symbol)
                .font(.system(size: 46, weight: .ultraLight))
                .foregroundStyle(.white.opacity(0.92))
                .shadow(color: .black.opacity(0.25), radius: 10, y: 5)
                .contentTransition(.symbolEffect(.replace))
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .offset(y: -14)
            VStack(alignment: .leading, spacing: 1) {
                Text(host.name.isEmpty ? (host.address.isEmpty ? "New Host" : host.address) : host.name)
                    .font(.headline)
                    .lineLimit(1)
                Text(trimmedAddress.isEmpty ? "No address yet" : host.pathLabel(trimmedAddress))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 14).padding(.vertical, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .glassEffect(.regular, in: .rect(cornerRadius: 16))
            .padding(8)
        }
        .frame(height: 150)
        .clipShape(.rect(cornerRadius: 24))
        .animation(.smooth, value: host.os)
        .accessibilityHidden(true)
    }

    @ViewBuilder private var testRow: some View {
        Button {
            Task { await runTest() }
        } label: {
            HStack {
                Label("Test Connection", systemImage: "antenna.radiowaves.left.and.right")
                Spacer()
                Group {
                    switch test {
                    case .idle: EmptyView()
                    case .testing: ProgressView()
                    case .ok(let ms, let name):
                        Label("\(name.map { "\($0) · " } ?? "")\(formatMs(ms))", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    case .failed:
                        Label("No answer", systemImage: "xmark.circle.fill").foregroundStyle(.red)
                    }
                }
                .font(.subheadline)
                .labelStyle(.titleAndIcon)
                .transition(.blurReplace)
            }
            .animation(.smooth, value: test)
        }
        .disabled(!valid || test == .testing)
    }

    private func runTest() async {
        test = .testing
        let addr = trimmedAddress
        if let r = await HostStatus.check(addr) {
            test = .ok(ms: r.rttMs, name: r.name)
            if host.name.trimmingCharacters(in: .whitespaces).isEmpty, let n = r.name { host.name = n }
        } else {
            test = .failed
        }
    }

    private var streamSummary: String {
        guard host.resolution != .mirror else { return "PC display as it is" }
        let o = StreamSession.options(for: host, screen: currentScreen)
        return "\(o.width) × \(o.height) · \(o.refresh_hz) Hz"
    }

    private func save() {
        host.address = trimmedAddress
        if host.name.trimmingCharacters(in: .whitespaces).isEmpty { host.name = host.address }
        library.upsert(host)
        dismiss()
    }
}
