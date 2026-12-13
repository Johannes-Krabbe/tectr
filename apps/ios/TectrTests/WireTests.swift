import Foundation
import TectrCore
import Testing

// Lines from crates/protocol/tests/fixtures, so the app reads and writes what the daemon does.

private func json(_ command: Command) throws -> [String: JSONValue] {
    let object = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(command))
    guard case .object(let fields) = object else { throw CocoaError(.coderReadCorrupt) }
    return fields
}

@Test func workspaceCommandsMatchTheProtocol() throws {
    #expect(try json(.closeWorkspace("w1", force: true)) == [
        "command": .string("close_workspace"), "workspace_id": .string("w1"), "force": .bool(true),
    ])
    #expect(try json(.openWorkspace("w1")) == ["command": .string("open_workspace"), "workspace_id": .string("w1")])
    #expect(try json(.listClosedWorkspaces) == ["command": .string("list_closed_workspaces")])
    #expect(try json(.removeWorkspace("w1", force: true)) == [
        "command": .string("remove_workspace"), "workspace_id": .string("w1"), "force": .bool(true),
    ])
}

@Test func closedWorkspacesAreRead() throws {
    let line = #"{"output":"closed_workspaces","workspaces":[{"id":"w1","name":"repo","path":"/repo","closed_at_ms":1700000000000,"topics":3}]}"#
    let output = try JSONDecoder().decode(Wire.CommandOutput.self, from: Data(line.utf8))
    guard case .closedWorkspaces(let workspaces) = output else {
        Issue.record("expected closed workspaces, got \(output)")
        return
    }
    #expect(workspaces.count == 1)
    #expect(workspaces[0].id == "w1")
    #expect(workspaces[0].path == "/repo")
    #expect(workspaces[0].closedAtMs == 1_700_000_000_000)
    #expect(workspaces[0].topics == 3)
}

@Test func netCommandsAndAnswersMatchTheProtocol() throws {
    #expect(try json(.startAddingDevice) == ["command": .string("start_adding_device")])
    #expect(try json(.confirmDevice(digits: "482913")) == ["command": .string("confirm_device"), "digits": .string("482913")])
    #expect(try json(.stopAddingDevice) == ["command": .string("stop_adding_device")])

    let code = #"{"output":"join_code","code":"tectr:devbox.tail1.ts.net:7768:ab:cd","expires_at_ms":5}"#
    guard case .joinCode(let text, let expires) = try JSONDecoder().decode(Wire.CommandOutput.self, from: Data(code.utf8)) else {
        Issue.record("expected a join code")
        return
    }
    #expect(text.hasPrefix("tectr:"))
    #expect(expires == 5)
    let added = #"{"output":"device_added","member":{"key":"k","name":"iPad","added_at_ms":1}}"#
    guard case .deviceAdded(let name) = try JSONDecoder().decode(Wire.CommandOutput.self, from: Data(added.utf8)) else {
        Issue.record("expected an added device")
        return
    }
    #expect(name == "iPad")
}

@Test func aDeviceOnAnotherTailnetSaysWhich() throws {
    let line = #"{"url":"net://k","net":"n1","connection":{"state":"not_on_tailnet","tailnet":"tail1.ts.net"},"state":null,"last_seen_ms":null}"#
    let device = try JSONDecoder().decode(Wire.Device.self, from: Data(line.utf8))
    #expect(device.net == "n1")
    #expect(device.connection == .notOnTailnet(tailnet: "tail1.ts.net"))
}

@Test func theNetsArriveWithTheirMembers() throws {
    let line = #"[{"id":"n1","domain":"tail1.ts.net","key":"k2","members":[{"key":"k1","name":"devbox","address":"devbox.tail1.ts.net:7768","added_at_ms":1},{"key":"k2","name":"iPhone","added_at_ms":2,"added_by":"k1"}],"machine":false}]"#
    let nets = try JSONDecoder().decode([Wire.NetView].self, from: Data(line.utf8))
    #expect(nets.count == 1)
    #expect(nets[0].members.map(\.name) == ["devbox", "iPhone"])
    #expect(nets[0].members[1].address == nil)
}
