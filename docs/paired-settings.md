# Managing calendars on a paired Mac installation

These controls apply to a pair that has already completed the handoff to the scheduled worker. They configure Google primary calendars and the existing Apple calendar destination. This is separate from setting up a new pair, the single-computer account list and the sample calendars.

## Change an existing setup

1. In **Sync health**, choose **Manage paired calendars**. Check which connections are active. Each checkbox under **Show Busy on** represents one direction. A reciprocal connection takes two selections.
2. Add an authorized Google primary address or remove a calendar from the draft. A Mac with native Google sign-in can request account access here. A Mac using the local connector needs that account available there. Each computer authenticates independently.
3. Select where to show private Busy time and where to keep previously approved reservations. Removing a calendar also drops its incoming and outgoing directions from the draft. Removing a connection keeps existing events and can leave old blocks in place.
4. Choose **Preview changes**. Check the calendar choices and the number of new blocks. The preview reads selected calendars. It stops if there is pending work, an unresolved change or any proposed deletion. A sign-in by itself never approves a connection.
5. Choose **Send to the other Mac for review**. The existing settings remain active. Open this screen on the second Mac within 30 minutes. Enter any new primary addresses and select the matching directions if this Mac cannot recognize them. Preview again. **Approve on this Mac and activate** accepts an exact match. The next scheduled run uses it.
6. Check **Sync health** after both computers report. Shared destinations count each managed block once. If a proposal expires or the primary changes, start with **Reload settings** and preview the current state. Cancel an unwanted pending proposal with **Cancel proposed changes**.

A disabled calendar is excluded from scheduled reads once the approved settings take effect. The worker retains the prior identities and ownership records. Removing a calendar from this list does not revoke a provider grant or remove the calendar from the operating system.

## Command line

Use the paired installation's CLI. The subcommand is `paired-settings`. Use `--json` for machine-readable output. Supply changes as a JSON object on standard input. The output of `show` contains private account names and belongs on the owner’s device.

| Action | Input and result |
| --- | --- |
| `show` | Reads the approved settings and any outstanding proposal. A recognized proposal includes `suggested`. |
| `sign-in` | Pass `calendar` with one address on the native sign-in Mac. |
| `preview` | Pass the complete `settings` object. Inspect `impact`, `approval` and `accept`. |
| `approve` | Pass the same `settings`, the exact `approval` from that Mac’s preview and the returned boolean `accept`. The proposer gets false. Only the second Mac can accept. |
| `cancel` | Pass the outstanding proposal's `approval` from `show`. |

For example, this draft sends busy time from the first primary to the second and to the existing Apple destination. It selects no destinations for previous reservations.

```json
{
  "settings": {
    "calendars": ["one@example.invalid", "two@example.invalid"],
    "directions": [
      ["one@example.invalid", "two@example.invalid"],
      ["one@example.invalid", "icloud"]
    ],
    "protected": []
  }
}
```

The draft replaces the entire selection. Sending an empty selection disconnects all directions after both approvals. A reordered list keeps the same identities. The shared record contains opaque identities, ordered directions, approval evidence and a revision. Local addresses stay on the authorizing computers. The health report includes numeric routing information and counts.

The installer upgrades software only. It checks the device, previous installation, backup and last scheduled pass while the worker is idle. It cannot grant an additional direction. A software change and a change to the owner's selected calendars are separate operations.
