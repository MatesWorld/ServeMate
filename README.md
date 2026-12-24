# ServeMate

ServeMate runs speech and text models on your computer so your apps and paired devices can use the same models.

## Quick start

[Install the build tools for your system](docs/build.md#prerequisites), then run the following commands. You can try the server without an account or a model.

```sh
git clone https://github.com/MatesWorld/ServeMate.git
cd ServeMate
cargo run --locked
```

Once ServeMate starts, open [settings](http://127.0.0.1:47800) on this computer. Leave the terminal open. Keep the Server Key it prints private.

## Connect your first client

In a second terminal on the same computer, ask the server for its version.

```sh
curl http://127.0.0.1:47800/v1/info
```

In Windows PowerShell, use `curl.exe`. Look for `"api":2` in the reply. The name `TalkMate Server` keeps older clients working.

To transcribe audio, [download a speech model](docs/reference.md#model-downloads) and [transcribe a sample](docs/reference.md#transcribe-a-sample). To stop the server, run `cargo run --locked -- stop` from the ServeMate folder.

## Documentation

- [Build and test](docs/build.md) on Windows, macOS or Linux.
- [Connect an app](docs/reference.md#connect-an-app), [add app settings](docs/apps.md) or [pair another device](docs/reference.md#other-devices).
- [Choose a provider](docs/reference.md#providers) and [see where your data goes](docs/reference.md#where-it-keeps-things).
- [Browse the commands](docs/reference.md#commands) and [HTTP API](docs/reference.md#the-interface).

## Reporting issues

The TalkMate team maintains ServeMate. We welcome bug reports and suggestions. We do not accept outside code or documentation changes.

[Report a bug](https://github.com/MatesWorld/ServeMate/issues/new) with your operating system, ServeMate version, steps to reproduce and the expected and actual results. Leave out keys, pairing codes, account details, recordings and transcripts. Check screenshots and logs for private information.

[Report security issues privately](SECURITY.md).

## Licence

ServeMate is source-available. Anyone can inspect the code, test it and make private changes. The [ServeMate Community Licence](LICENSE) covers official downloads and copies you build yourself, including self-hosted installations.

- Personal use is always free, regardless of where you work.
- Freelancers and organisations with fewer than 100 people can use ServeMate for work free of charge.
- At 100 people or more, the organisation needs a paid written agreement before work use. Count the whole organisation, even if only one person uses ServeMate.

If you choose your own tools for client work, count the people in your own organisation. If the client supplies ServeMate or requires its use, the rule also applies to the client.

We use the honour system. No activation is required. Existing written agreements take precedence for the uses they cover. [Contact us about an agreement](mailto:support@gettalkmate.com).

Your TalkMate terms cover the bundled copy of ServeMate when you use it through TalkMate. Standalone use and use with other apps follow the ServeMate rules above, even if you use the bundled copy.

Independent apps, including paid apps, can connect to a separately installed copy through the documented API. Users still need permission for their own use. Bundling, hosting for others, resale, redistribution and incorporating ServeMate code or assets into another product require separate written permission.

See the notices for the [settings page](web/NOTICES.md), [speech engine](native/transcribe-cpp-sys/THIRD-PARTY-LICENSES.md) and [test recordings](resources/device-test/ATTRIBUTION.txt). Each model download is subject to its provider’s terms.
