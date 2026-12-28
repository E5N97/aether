# Privacy

This is about **Aether**, the program for Windows and Mac. Zephyr, the iPad and iPhone app, is a separate product.

**Aether has no account, no analytics, no advertising and no crash reports. Nothing about you, your computer or what
you do on it is sent to Aether's developer.** Apart from the check for new versions described below, Aether will not
transfer any information to other networked systems unless you ask it to by connecting a device.

## What leaves your computer

- **To your own devices.** Picture, sound, clipboard and files go straight to an iPad or iPhone that you approved on
  the computer, and only while it is connected. The connection is encrypted and there is no server in between. If you
  connect over Tailscale, [Tailscale's privacy policy](https://tailscale.com/privacy-policy) covers its part.
- **On your local network.** Aether announces the computer's name, its system (Windows or macOS) and its local
  addresses, so that your devices find it without typing an address.
- **To GitHub, on Windows.** Once a day, Aether asks GitHub which version is the newest. It sends nothing about you or
  your computer; as with any website you open, GitHub sees your internet address
  ([GitHub's privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement)).
  An update is downloaded only when you choose to install it. You can turn the check off in the menu of Aether's
  taskbar icon.

## What stays on your computer

In `C:\ProgramData\Aether` on Windows, and `~/Library/Application Support/Aether` on a Mac:

- your settings, and the key that identifies this computer to your devices;
- the devices you approved: name, system, key fingerprint, and when they last connected;
- logs for finding problems, with network addresses, the kind and size of what was copied between devices, and the
  figures of the last ten sessions: which device, when, and how fast the connection was. They hold no picture, no
  sound, nothing you typed and not what you copied.

Files that you send from a device are saved in your Downloads folder.

You can remove a device at any time from the menu of Aether's icon.

## Questions

[Open an issue](https://github.com/E5N97/aether/issues) on GitHub.
