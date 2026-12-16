# Two-computer takeover and handback trial

Home starts as the writer. Travel runs the invented calendar service and a standby worker. When the trial stops Home’s worker, Travel must take over after the existing lease expires and update the same recurring appointment. The returned Home worker must respect Travel’s lease. Travel then hands control back explicitly, and Home processes a cancellation. The independently observed provider writes and the final state on both computers go into the fixture receipt.

## Rehearse on one computer

Build the CLI with `--features disposable-providers` and point the rehearsal at that executable. Use a new private output directory for each invocation.

```sh
python3 -B tests/disposable/physical_pair.py rehearse \
  --binary /path/to/disposable/synthesis-calendar-sync \
  --output /path/to/new-rehearsal --repeat
```

The rehearsal creates its own two local profiles, signs them into the simulated Google service with fixture grants, pairs them, and launches the same two worker entry points used for the physical trial. The receipt labels this run as two profiles on one computer. `--repeat` runs a second trial with the same enrolled profiles and Google document. Its receipts are under `same-enrollment`. Each round’s `admission.json` records the refusal checks that ran before any calendar write.

Add `--tls` to exercise the private-network transport entirely on loopback. The rehearsal generates temporary Home and Travel certificates, checks that an unpaired peer is refused, and sends Home’s real fixture calendar and phase requests through TLS. The two simulated computers use separate loopback ports on one host. The simulated Google coordination service stays local. The transport checks are recorded in `mutual-tls.json`.

## Prepare the physical pair

1. Install a CLI built with `--features google-coordination-pilot` on each computer. This build uses Google for device coordination and fixes all calendar requests to the loopback fixture. The workers check the build mode before reading the supplied profile.
2. Use the product’s **Sync devices** page and a dedicated local profile on each computer. Sign in to Google on each device. Either computer can create the single pilot group. Use its private pairing code to join from the other computer, then enroll both. If Travel already created the group, Home joins that same group. If both are already enrolled in an unused group in shared observation, continue with it. Enrollment makes a device eligible. Home takes the first write lease only after both operators approve this trial. Keep each computer’s profile, grant and device identity there. Both profiles must start with zero calendar accounts, routes and confirmed migration links.
3. Read `coordination profile` on each computer. The nonsecret `group_fingerprint` must agree. Note the exact enrolled device names. The fixture checks those names, the group and the two distinct computers. A new group must have no holder, pending writes, prior sync progress or previously published policy. A completed trial can be repeated with the same enrolled profiles and their local completion markers.
4. Choose either an existing private loopback forward or the mutual TLS option below. Both use the **same loopback calendar port** on Home and Travel. Keep both computers awake and their pilot profiles dedicated to the trial.

## Connect using an existing forward

Use the previously authorized private forward from Home’s `127.0.0.1` to Travel’s `127.0.0.1`. From the checkout on Travel, start the fixture in its own terminal. Supply a new private evidence directory, the loopback port and the two enrolled names.

```sh
python3 -B tests/disposable/physical_pair.py serve \
  --run-dir /path/to/new-evidence --port "$PILOT_PORT" \
  --home-name "$HOME_DEVICE" --travel-name "$TRAVEL_DEVICE"
```

## Connect over private Wi-Fi or Ethernet using mutual TLS

Both Macs need Python 3.11 or later with TLS 1.3 support and the OpenSSL command. Pick Travel’s explicit private IPv4 interface address and a reachable TLS port distinct from the loopback calendar port. The supported network ranges are `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`. This option needs peer connectivity already permitted by the network. The helper makes no changes to Remote Login or the firewall.

On **each Mac**, choose a new private directory and generate a role-specific identity. Set `PILOT_ROLE` to `home` or `travel` on its respective computer.

```sh
python3 -B tests/disposable/physical_pair_tls.py keys \
  --role "$PILOT_ROLE" --dir "$PILOT_KEYS"
```

Exchange **only each public.pem certificate** and compare its printed SHA-256 fingerprint with the original on the other Mac’s screen or through a separate, trusted channel. Home needs Travel’s public certificate, verified fingerprint, private IPv4 address, TLS port and current run ID. Travel needs Home’s public certificate and verified fingerprint. Keep each `private.pem` on the Mac that generated it. The certificates use role names and expire after one day. The listener lifetime defaults to 30 minutes and can be set from 1 to 60 minutes.

On **Travel**, start the fixture with the TLS option. The underlying calendar service still binds to loopback.

```sh
python3 -B tests/disposable/physical_pair.py serve \
  --run-dir /path/to/new-evidence --port "$PILOT_PORT" \
  --home-name "$HOME_DEVICE" --travel-name "$TRAVEL_DEVICE" \
  --tls-address "$TRAVEL_PRIVATE_IPV4" --tls-port "$PILOT_TLS_PORT" \
  --tls-keys "$PILOT_KEYS" --tls-home-cert "$HOME_PUBLIC_CERT" \
  --tls-home-sha256 "$HOME_CERT_SHA256"
```

On **Home**, start the loopback adapter with the run ID printed by Travel.

```sh
python3 -B tests/disposable/physical_pair_tls.py home \
  --travel-address "$TRAVEL_PRIVATE_IPV4" --tls-port "$PILOT_TLS_PORT" \
  --port "$PILOT_PORT" --run-id "$PILOT_RUN" --keys "$PILOT_KEYS" \
  --travel-cert "$TRAVEL_PUBLIC_CERT" --travel-sha256 "$TRAVEL_CERT_SHA256"
```

Home’s CLI sees its usual loopback fixture. The TLS connection permits reads of the invented Google calendar, operations on its Outlook destination and Home’s own trial phases. Google coordination stays on each Mac’s independent connection. The trial’s listener closes when the session ends or its time limit is reached. Home’s adapter also exits when it receives the final status.

## Run the two workers

The fixture prints its `run_id`. On each computer, submit the following command with that ID, its own local pilot CLI and enrolled profile, and its own new work directory. Set `PILOT_ROLE` to `home` on Home and `travel` on Travel. `PILOT_GROUP` is the locally verified fingerprint. The two explicit approvals cover one invented Google-to-Outlook Busy route, activation, handback, its removal and the return to observation.

```sh
python3 -B tests/disposable/physical_pair.py worker \
  --binary "$PILOT_CLI" --profile "$PILOT_PROFILE" \
  --work-dir /path/to/new-worker-evidence --role "$PILOT_ROLE" \
  --port "$PILOT_PORT" --run-id "$PILOT_RUN" --group "$PILOT_GROUP" \
  --approve-fixture-run
```

While the trial is running, this read-only command shows the current phase and which computer is expected next.

```sh
python3 -B tests/disposable/physical_pair.py status \
  --port "$PILOT_PORT" --run-id "$PILOT_RUN"
```

## Read the receipt

Travel’s `result.json` records a pass only after the fixture has seen Home create two Busy occurrences, Travel move one in place with the same destination ID, and Home remove the cancelled occurrence. The sibling keeps its original ID through handback. Retiring the fixture route then removes the remaining owned copy. The unrelated destination records must match their original contents.

Both enrolled devices pull the published empty configuration and return to local and shared observation. The worker removes its two temporary account rows after checking their exact identities and stored values. If its preview creates a local model decision for the trial’s unique invented title, the worker removes that matching cache entry. The completion marker identifies the same group, device, policy and final generation for a future trial. A future real-calendar pilot starts with empty accounts and routes and requires its own connections, review and activation.

If a worker stops early, inspect its `interruption.json` and Travel’s `result.json` before starting any further test. An armed worker stops its own child process and tries to restore shared observation on the verified pilot policy. The interruption receipt says whether observation could be verified. Other routes, profiles and groups are ineligible for automatic cleanup.

## Close an interrupted trial in observation

The pilot builds support one narrow recovery case. The pair must have completed a previous trial. A single writer created the original two Busy blocks in the next trial, with no subsequent edits. The workers and the disposable calendar service are now stopped. Preserve the final provider audit and the previous completion witnesses. Confirm the two copies belonged exclusively to the discarded in-memory service. This procedure cannot retire events on a persistent provider.

1. Check that both local profiles and the shared group are observing, with both computers enrolled, no holder, no conflict and no pending operations. The interrupted generation must equal the previous clean generation plus two.
2. Compute the evidence fingerprint from the archived provider audit. Use the core fingerprint function with four arguments in order, the literal `interrupted-fixture-v1`, the direction ID, then both distinct owned keys in ascending order. Each field is UTF-8 with an eight-byte big-endian length prefix. See [the local recovery test](interrupted_pilot.py).
3. Preview on each pilot with its explicit data directory, `pilot retire-interrupted --generation <number> --evidence <digest>`. Check the digest independently on the computer that created the blocks. A mismatched generation, account, direction, receipt or authority stops the operation.
4. The last writer can add `--confirm` after both checks. It retires only the matched fixture records in the encrypted coordination document, keeping observation enabled. The standby must wait for an empty policy and the two corresponding retirement records before it can finish the same operation locally. An interruption after the shared change leaves local changes transactional. Preview again on the affected computer before retrying.
5. Verify zero accounts, directions, owned receipts and pending operations on both computers. Preserve the original trial verdict and previous completion witness. A cleanup receipt alone does not qualify the trial as a successful handback or authorize another run.
