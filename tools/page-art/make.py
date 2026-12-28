"""Draws the banner and the host cards on the README. Run from anywhere: python tools/page-art/make.py"""
import base64, pathlib

HERE = pathlib.Path(__file__).parent
OUT = HERE.parent.parent / "docs" / "assets"
FONT = """.s{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Display","Segoe UI",Inter,sans-serif}"""
STILL = "@media (prefers-reduced-motion:reduce){*{animation:none!important}}"


def svg(name, w, h, label, css, defs, body):
    OUT.joinpath(name).write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" '
        f'width="{w}" height="{h}" role="img" aria-label="{label}">\n<title>{label}</title>\n'
        f"<defs><style>{FONT}\n{css}\n{STILL}</style>\n{defs}</defs>\n{body}\n</svg>\n",
        encoding="utf-8", newline="\n")


# ---------------------------------------------------------------- the banner
def hero():
    bird = base64.b64encode(HERE.joinpath("phoenix.png").read_bytes()).decode()
    css = """
.fl{animation:fl 6s ease-in-out infinite}
.gl{animation:gl 6s ease-in-out infinite;transform-origin:206px 178px}
.w{fill:none;stroke-linecap:round;stroke-dasharray:22 78;animation:w 7s linear infinite}
.e{animation:e 5s ease-out infinite;opacity:0}
@keyframes fl{0%,100%{transform:translateY(5px)}50%{transform:translateY(-7px)}}
@keyframes gl{0%,100%{opacity:.55;transform:scale(.94)}50%{opacity:1;transform:scale(1.06)}}
@keyframes w{from{stroke-dashoffset:100}to{stroke-dashoffset:0}}
@keyframes e{0%{opacity:0;transform:translate(0,0)}15%{opacity:.95}100%{opacity:0;transform:translate(var(--x),-190px)}}"""
    defs = """<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#0c2a63"/><stop offset=".5" stop-color="#061231"/><stop offset="1" stop-color="#02040c"/></linearGradient>
<radialGradient id="glow"><stop offset="0" stop-color="#3b9bff" stop-opacity=".5"/><stop offset=".55" stop-color="#1d4ed8" stop-opacity=".18"/><stop offset="1" stop-color="#1e3a8a" stop-opacity="0"/></radialGradient>
<linearGradient id="wind" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="900" y2="0"><stop offset="0" stop-color="#3b82f6" stop-opacity="0"/><stop offset=".45" stop-color="#60a5fa"/><stop offset="1" stop-color="#67e8f9" stop-opacity="0"/></linearGradient>
<linearGradient id="word" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#a9ccff"/></linearGradient>
<clipPath id="card"><rect width="900" height="340" rx="22"/></clipPath>"""
    winds = [("M-40 92 C180 30,330 150,520 84 S800 40,960 92", 2.2, .55, 0, 8),
             ("M-40 150 C160 210,360 90,560 158 S820 200,960 140", 1.4, .4, -2.5, 9.5),
             ("M-40 262 C200 210,380 318,600 258 S820 220,960 272", 2.6, .5, -4, 8.5),
             ("M-40 306 C220 340,420 262,640 310 S840 320,960 296", 1.3, .35, -1.2, 11),
             ("M-40 40 C240 74,420 8,640 44 S840 66,960 30", 1.2, .35, -5.5, 10)]
    b = ['<g clip-path="url(#card)"><rect width="900" height="340" fill="url(#bg)"/>']
    for d, sw, op, delay, dur in winds:
        b.append(f'<path class="w" pathLength="100" d="{d}" stroke="url(#wind)" stroke-width="{sw}" opacity="{op}" '
                 f'style="animation-delay:{delay}s;animation-duration:{dur}s"/>')
    b.append('<circle class="gl" cx="206" cy="178" r="190" fill="url(#glow)"/>')
    for i in range(16):
        x, y = 128 + (i * 53) % 170, 300 - (i * 29) % 70
        b.append(f'<circle class="e" cx="{x}" cy="{y}" r="{1.1 + (i % 4) * .55:.2f}" fill="{"#67e8f9" if i % 3 else "#93c5fd"}" '
                 f'style="--x:{(i * 37) % 90 - 30}px;animation-delay:{-i * .61:.2f}s;animation-duration:{4 + i % 4}s"/>')
    b.append(f'<g class="fl"><image x="30" y="-4" width="356" height="356" href="data:image/png;base64,{bird}"/></g>')
    b.append('<text x="408" y="152" class="s" font-size="84" font-weight="750" letter-spacing="-2.5" fill="url(#word)">Aether</text>'
             '<text x="412" y="190" class="s" font-size="21" font-weight="550" fill="#e3eeff">Your PC or Mac, on iPad and iPhone.</text>'
             '<text x="412" y="217" class="s" font-size="14.5" fill="#93b8f5">The host for Zephyr. No cloud, no account, no relay.</text>')
    x = 412
    for t, w in (("120 Hz", 72), ("≈21 ms to glass", 126), ("Windows and Mac", 134), ("Open source", 102)):
        b.append(f'<rect x="{x}" y="242" width="{w}" height="30" rx="15" fill="#fff" fill-opacity=".08" stroke="#7ab0ff" stroke-opacity=".4"/>'
                 f'<text x="{x + w / 2}" y="262" text-anchor="middle" class="s" font-size="13" font-weight="600" fill="#e3eeff">{t}</text>')
        x += w + 9
    b.append('</g><rect x=".5" y=".5" width="899" height="339" rx="21.5" fill="none" stroke="#7ab0ff" stroke-opacity=".22"/>')
    svg("hero.svg", 900, 340, "Aether, your PC or Mac on iPad and iPhone: a blue phoenix in the wind", css, defs, "\n".join(b))


THEMES = {
    "dark": dict(bg0="#0a0c12", bg1="#0f1a30", line="#ffffff", lo=".10", ink="#f3f5f9", dim="#a1a9b8", card="#ffffff", co=".045",
                 key="#ffffff", ko=".13", screen="#04060b", so=".22", ok="#34d399"),
    "light": dict(bg0="#f9fbff", bg1="#e9f1ff", line="#0b2350", lo=".13", ink="#111827", dim="#5b6577", card="#ffffff", co=".85",
                  key="#0b2350", ko=".10", screen="#ffffff", so=".30", ok="#059669"),
}


# ---------------------------------------------------------------- what the host does
def cards(theme, c):
    css = """
.fan{animation:fan 1.1s linear infinite}
.in{animation:in 2.4s linear infinite;opacity:0}
.ou{animation:ou .8s linear infinite;opacity:0}
.sa{animation:sa 8s ease-in-out infinite}
.sb{animation:sb 8s ease-in-out infinite;opacity:0}
.la{animation:la 8s linear infinite}
.lb{animation:lb 8s linear infinite;opacity:0}
.kc{animation:kc 5s linear infinite;opacity:0}
.sh{animation:sh 5s cubic-bezier(.3,0,.2,1) infinite}
.op{animation:op 5s linear infinite;opacity:0}
.cd{animation:cd 5s linear infinite}
.al{animation:al 5s linear infinite;opacity:0}
.tk{animation:tk 5s cubic-bezier(.3,1.6,.5,1) infinite;transform-box:fill-box;transform-origin:center}
.pu{animation:pu 5s ease-out infinite;opacity:0;transform-origin:62px 66px}
.on{animation:on 5s linear infinite}
.zz{animation:zz 5s linear infinite;opacity:0}
.to{animation:to 6s cubic-bezier(.2,.8,.2,1) infinite}
.pr{animation:pr 6s linear infinite;transform-origin:120px 0}
.dn{animation:dn 6s linear infinite}
@keyframes fan{to{transform:rotate(360deg)}}
@keyframes in{0%{transform:translateX(0);opacity:0}20%{opacity:.9}75%{opacity:.9}100%{transform:translateX(38px);opacity:0}}
@keyframes ou{0%{transform:translateX(0);opacity:0}15%{opacity:1}80%{opacity:1}100%{transform:translateX(40px);opacity:0}}
@keyframes sa{0%,40%{opacity:1;transform:scale(1,1)}47%,93%{opacity:0;transform:scale(1.28,.86)}100%{opacity:1;transform:scale(1,1)}}
@keyframes sb{0%,40%{opacity:0;transform:scale(.8,1.16)}47%,93%{opacity:1;transform:scale(1,1)}100%{opacity:0;transform:scale(.8,1.16)}}
@keyframes la{0%,40%{opacity:1}44%,96%{opacity:0}100%{opacity:1}}
@keyframes lb{0%,43%{opacity:0}47%,93%{opacity:1}97%,100%{opacity:0}}
@keyframes kc{0%,8%{opacity:0}11%,60%{opacity:1}66%,100%{opacity:0}}
@keyframes sh{0%,42%{transform:translateY(0)}50%,88%{transform:translateY(-9px)}96%,100%{transform:translateY(0)}}
@keyframes op{0%,42%{opacity:0}50%,88%{opacity:1}96%,100%{opacity:0}}
@keyframes cd{0%,6%{opacity:0}14%,92%{opacity:1}100%{opacity:0}}
@keyframes al{0%,42%{opacity:0}46%,92%{opacity:1}100%{opacity:0}}
@keyframes tk{0%,48%{transform:scale(0)}56%,92%{transform:scale(1)}98%,100%{transform:scale(0)}}
@keyframes pu{0%{opacity:0;transform:scale(.15)}4%{opacity:.9}34%,100%{opacity:0;transform:scale(1)}}
@keyframes on{0%,42%{opacity:0}52%,90%{opacity:1}98%,100%{opacity:0}}
@keyframes zz{0%{opacity:0;transform:translateY(5px)}10%,34%{opacity:1}42%,100%{opacity:0;transform:translateY(-6px)}}
@keyframes to{0%,6%{transform:translateX(170px)}16%,90%{transform:translateX(0)}100%{transform:translateX(170px)}}
@keyframes pr{0%,26%{transform:scaleX(0)}62%,100%{transform:scaleX(1)}}
@keyframes dn{0%,64%{opacity:0}69%,100%{opacity:1}}"""
    scr = f'fill="{c["screen"]}" stroke="{c["line"]}" stroke-opacity="{c["so"]}"'
    soft = f'fill="{c["key"]}" fill-opacity="{c["ko"]}"'
    defs = (f'<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{c["bg0"]}"/><stop offset="1" stop-color="{c["bg1"]}"/></linearGradient>\n'
            '<linearGradient id="hot" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#22d3ee"/><stop offset="1" stop-color="#3b82f6"/></linearGradient>\n'
            '<linearGradient id="wall" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#1d4ed8"/><stop offset=".6" stop-color="#3b82f6"/><stop offset="1" stop-color="#67e8f9"/></linearGradient>\n'
            '<clipPath id="desk"><rect x="37" y="17" width="198" height="108" rx="10"/></clipPath>')

    # A graphics card: whole pictures in, small packets out.
    blades = "".join(f'<path d="M0 -5C7 -9,11 -15,8 -21C2 -20,-3 -13,0 -5Z" fill="{c["dim"]}" fill-opacity=".75" transform="rotate({a})"/>' for a in range(0, 360, 45))
    gpu = ""
    for n in range(2):
        gpu += f'<rect class="in" x="6" y="58" width="28" height="20" rx="4" fill="url(#wall)" style="animation-delay:{-n * 1.2}s"/>'
    for n, y in enumerate((60, 68, 76)):
        gpu += f'<rect class="ou" x="222" y="{y - 2}" width="9" height="5" rx="2.5" fill="url(#hot)" style="animation-delay:{-n * .27:.2f}s"/>'
    gpu += (f'<rect x="50" y="30" width="172" height="76" rx="13" {scr} stroke-width="1.5"/><rect x="82" y="106" width="92" height="7" rx="2" {soft}/>')
    for x in (97, 175):
        gpu += f'<circle cx="{x}" cy="68" r="28" {soft}/><g transform="translate({x} 68)"><g class="fan">{blades}</g><circle r="6" fill="url(#hot)"/></g>'

    # The virtual display takes the shape of the device.
    def screen(cls, w, h, label):
        x, y = -w / 2, -h / 2
        return (f'<g transform="translate(136 62)"><g class="{cls}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="9" fill="url(#wall)"/>'
                f'<rect x="{x + 12}" y="{y + 12}" width="{w * .44}" height="{h * .44}" rx="4" fill="#fff" fill-opacity=".85"/><rect x="{x + w * .5}" y="{y + h * .36}" width="{w * .38}" height="{h * .4}" rx="4" fill="#fff" fill-opacity=".45"/>'
                f'<rect x="{-w * .2}" y="{-y - 9}" width="{w * .4}" height="5" rx="2.5" fill="#fff" fill-opacity=".7"/><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="9" fill="none" stroke="{c["line"]}" stroke-opacity="{c["so"]}" stroke-width="1.5"/></g></g>'
                f'<g class="{cls.replace("s", "l")}"><text x="136" y="130" text-anchor="middle" class="s" font-size="12.5" font-weight="600" fill="{c["dim"]}">{label}</text></g>')
    fit = screen("sa", 116, 87, "iPad · 2752×2064") + screen("sb", 178, 82, "iPhone · 2868×1320")

    # Ctrl, Alt, Del, and the lock opens.
    lock = ('<g class="sh"><path d="M122 46V34a14 14 0 0 1 28 0V46" fill="none" stroke="' + c["dim"] + '" stroke-width="6" stroke-linecap="round"/></g>'
            f'<rect x="112" y="44" width="48" height="38" rx="9" fill="{c["dim"]}"/><rect class="op" x="112" y="44" width="48" height="38" rx="9" fill="url(#hot)"/>'
            f'<circle cx="136" cy="60" r="4.5" fill="{c["bg0"]}"/><rect x="134" y="61" width="4" height="11" rx="2" fill="{c["bg0"]}"/>')
    for i, (x, w, t) in enumerate(((58, 50, "Ctrl"), (114, 44, "Alt"), (164, 50, "Del"))):
        lock += (f'<rect x="{x}" y="98" width="{w}" height="28" rx="8" {soft}/><rect class="kc" x="{x}" y="98" width="{w}" height="28" rx="8" fill="url(#hot)" style="animation-delay:{i * .32:.2f}s"/>'
                 f'<text x="{x + w / 2}" y="116.500" text-anchor="middle" class="s" font-size="12.5" font-weight="600" fill="{c["ink"]}">{t}</text>')

    # The same code on both screens, then Allow.
    code = (f'<rect x="26" y="30" width="92" height="70" rx="10" {scr}/><rect x="154" y="28" width="92" height="66" rx="8" {scr}/><path d="M186 94h28l4 14h-36z" {soft}/>'
            f'<g class="cd"><text x="72" y="71" text-anchor="middle" class="s" font-size="17" font-weight="700" fill="{c["ink"]}">482 913</text>'
            f'<text x="200" y="56" text-anchor="middle" class="s" font-size="17" font-weight="700" fill="{c["ink"]}">482 913</text></g>'
            f'<rect x="176" y="67" width="48" height="18" rx="9" {soft}/><rect class="al" x="176" y="67" width="48" height="18" rx="9" fill="url(#hot)"/>'
            f'<text x="200" y="80" text-anchor="middle" class="s" font-size="11" font-weight="650" fill="{c["ink"]}">Allow</text>'
            f'<g class="tk"><circle cx="136" cy="65" r="15" fill="{c["ok"]}"/><path d="M129 65.500l5 5 9-10" fill="none" stroke="#fff" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/></g>'
            f'<text x="72" y="122" text-anchor="middle" class="s" font-size="11" fill="{c["dim"]}">iPad</text><text x="200" y="122" text-anchor="middle" class="s" font-size="11" fill="{c["dim"]}">Your PC</text>')

    # A call on the network, and the computer wakes.
    wake = "".join(f'<circle class="pu" cx="62" cy="66" r="92" fill="none" stroke="#3b82f6" stroke-width="2" style="animation-delay:{n * .45:.2f}s"/>' for n in range(3))
    wake = (f'<svg x="0" y="0" width="272" height="140" viewBox="0 0 272 140">{wake}</svg>'
            f'<rect x="38" y="38" width="48" height="58" rx="8" fill="{c["bg0"]}"/><rect x="38" y="38" width="48" height="58" rx="8" {scr}/><circle cx="62" cy="67" r="9" fill="url(#hot)"/>'
            f'<rect x="150" y="30" width="94" height="66" rx="8" fill="{c["bg0"]}"/><rect x="150" y="30" width="94" height="66" rx="8" {scr}/><path d="M183 96h28l4 14h-36z" {soft}/>'
            '<g class="on"><rect x="150" y="30" width="94" height="66" rx="8" fill="url(#wall)"/><rect x="162" y="42" width="40" height="28" rx="4" fill="#fff" fill-opacity=".85"/><rect x="180" y="86" width="34" height="4" rx="2" fill="#fff" fill-opacity=".7"/></g>')
    for i, (x, y, fs) in enumerate(((186, 72, 13), (197, 62, 16), (210, 50, 19))):
        wake += f'<text class="zz s" x="{x}" y="{y}" font-size="{fs}" font-weight="700" fill="{c["dim"]}" style="animation-delay:{i * .15:.2f}s">z</text>'

    # A note from the tray.
    upd = (f'<rect x="36" y="16" width="200" height="110" rx="11" {scr}/><g clip-path="url(#desk)"><rect x="37" y="107" width="198" height="18" {soft}/>')
    for i in range(4):
        upd += f'<rect x="{112 + i * 13}" y="112" width="8" height="8" rx="2.5" {soft}/>'
    upd += ('<circle cx="222" cy="116" r="4.500" fill="url(#hot)"/>'
            f'<g class="to"><rect x="78" y="40" width="148" height="58" rx="9" fill="{c["bg0"]}"/><rect x="78" y="40" width="148" height="58" rx="9" {soft} stroke="{c["line"]}" stroke-opacity="{c["so"]}"/>'
            '<rect x="88" y="51" width="24" height="24" rx="6" fill="url(#hot)"/><path d="M100 56v11m-4.500-4.500l4.500 4.500 4.500-4.500" fill="none" stroke="#fff" stroke-width="2.200" stroke-linecap="round" stroke-linejoin="round"/>'
            f'<text x="120" y="62" class="s" font-size="11.500" font-weight="650" fill="{c["ink"]}">New version</text><text x="120" y="75" class="s" font-size="10" fill="{c["dim"]}">Click to update</text>'
            f'<rect x="120" y="84" width="94" height="5" rx="2.500" {soft}/><rect class="pr" x="120" y="84" width="94" height="5" rx="2.500" fill="url(#hot)"/>'
            f'<g class="dn"><circle cx="208" cy="57" r="8" fill="{c["ok"]}"/><path d="M204.300 57.200l2.700 2.700 4.800-5.300" fill="none" stroke="#fff" stroke-width="1.900" stroke-linecap="round" stroke-linejoin="round"/></g></g></g>')

    items = [("Tuned for your GPU", "Direct AMF on AMD, direct NVENC on", "NVIDIA, VideoToolbox on a Mac", gpu),
             ("A display that fits", "A virtual screen in your device's own", "shape, so nothing is scaled", fit),
             ("Past the lock screen", "Sign in with Face ID; on Windows, UAC", "prompts and Ctrl+Alt+Del too", lock),
             ("You approve every device", "Both screens show the same code;", "nobody connects until you allow it", code),
             ("Found and woken", "Shows up on your network by itself,", "and wakes when you tap it", wake),
             ("Updates in a click", "The Windows host spots a new version,", "downloads it and checks it", upd)]
    b = ['<rect width="900" height="494" rx="20" fill="url(#bg)"/>'
         f'<rect x=".5" y=".5" width="899" height="493" rx="19.5" fill="none" stroke="{c["line"]}" stroke-opacity="{c["lo"]}"/>']
    for i, (t, l1, l2, art) in enumerate(items):
        x, y = 24 + (i % 3) * 290, 24 + (i // 3) * 229
        b.append(f'<g transform="translate({x} {y})"><rect width="272" height="217" rx="16" fill="{c["card"]}" fill-opacity="{c["co"]}" stroke="{c["line"]}" stroke-opacity="{c["lo"]}"/>{art}'
                 f'<text x="18" y="163" class="s" font-size="15.5" font-weight="650" fill="{c["ink"]}">{t}</text>'
                 f'<text x="18" y="182" class="s" font-size="12.5" fill="{c["dim"]}">{l1}</text><text x="18" y="198" class="s" font-size="12.5" fill="{c["dim"]}">{l2}</text></g>')
    svg(f"host-{theme}.svg", 900, 494, "What the Aether host does: tuned for your GPU, a display that fits, past the lock screen, you approve every device, found and woken, updates in a click",
        css, defs, "\n".join(b))


# ---------------------------------------------------------------- Face ID opens the computer
def faceid(theme, c):
    css = """
.ck,.sc,.gl,.dt{opacity:0}
.q{animation:9s linear infinite;animation-fill-mode:both}
.sc{animation-name:sc;animation-timing-function:ease-in-out}
.gl{animation-name:gl}
.go{animation-name:go}
.ck{animation-name:ck;animation-timing-function:cubic-bezier(.3,1.6,.5,1);transform-box:fill-box;transform-origin:center}
.bu{animation-name:bu;transform-box:fill-box;transform-origin:center}
.dt{animation-name:dt;animation-timing-function:cubic-bezier(.5,0,.5,1)}
.ky{animation-name:ky}
.fd{animation-name:fd}
.lk{animation-name:lk;animation-timing-function:cubic-bezier(.5,0,.2,1)}
.wn{animation-name:wn;animation-timing-function:cubic-bezier(.2,.9,.3,1);transform-box:fill-box;transform-origin:center}
.s1{animation-name:s1}.s2{animation-name:s2}.s3{animation-name:s3}
@keyframes sc{0%,5%{transform:translateY(-34px);opacity:0}7%{opacity:1}13%{transform:translateY(34px)}20%{transform:translateY(-34px);opacity:1}22%,100%{transform:translateY(-34px);opacity:0}}
@keyframes gl{0%,21%{opacity:1}24%,95%{opacity:0}99%,100%{opacity:1}}
@keyframes go{0%,5%{opacity:0}9%,20%{opacity:1}24%,100%{opacity:0}}
@keyframes ck{0%,22%{opacity:0;transform:scale(.3)}27%,94%{opacity:1;transform:scale(1)}98%,100%{opacity:0;transform:scale(.3)}}
@keyframes bu{0%,2%{transform:scale(1)}4%{transform:scale(.93)}6%,100%{transform:scale(1)}}
@keyframes dt{0%,28%{transform:translateX(0);opacity:0}30%{opacity:1}43%{transform:translateX(336px);opacity:1}44%,100%{transform:translateX(336px);opacity:0}}
@keyframes ky{0%,30%{stroke-opacity:.3}36%,44%{stroke-opacity:1}54%,100%{stroke-opacity:.3}}
@keyframes fd{0%,42%{opacity:0}43%,97%{opacity:1}98%,100%{opacity:0}}
@keyframes lk{0%,58%{transform:translateY(0);opacity:1}67%,93%{transform:translateY(-176px);opacity:1}93.1%{transform:translateY(0);opacity:0}98%,100%{transform:translateY(0);opacity:1}}
@keyframes wn{0%,61%{transform:scale(.8);opacity:0}70%,100%{transform:scale(1);opacity:1}}
@keyframes s1{0%,2%{opacity:.6}5%,26%{opacity:1}32%,100%{opacity:.6}}
@keyframes s2{0%,27%{opacity:.6}31%,46%{opacity:1}54%,100%{opacity:.6}}
@keyframes s3{0%,54%{opacity:.6}62%,94%{opacity:1}99%,100%{opacity:.6}}"""
    ok = c.get("ok") or ("#34d399" if theme == "dark" else "#059669")
    a0, a1, w0, w1, w2 = FACE
    scr = f'fill="{c["screen"]}" stroke="{c["line"]}" stroke-opacity="{c["so"]}"'
    soft = f'fill="{c["key"]}" fill-opacity="{c["ko"]}"'
    defs = (f'<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{c["bg0"]}"/><stop offset="1" stop-color="{c["bg1"]}"/></linearGradient>\n'
            f'<linearGradient id="hot" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{a0}"/><stop offset="1" stop-color="{a1}"/></linearGradient>\n'
            f'<linearGradient id="ln" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="{a1}" stop-opacity="0"/><stop offset=".5" stop-color="{a1}"/><stop offset="1" stop-color="{a1}" stop-opacity="0"/></linearGradient>\n'
            f'<linearGradient id="wall" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{w0}"/><stop offset=".6" stop-color="{w1}"/><stop offset="1" stop-color="{w2}"/></linearGradient>\n'
            '<clipPath id="scn"><rect x="6" y="6" width="272" height="164" rx="8"/></clipPath>')

    def glyph(paint, cls):
        corner = "".join(f'<path d="M-34 -17V-25a9 9 0 0 1 9 -9H-17" transform="rotate({r})"/>' for r in (0, 90, 180, 270))
        return (f'<g class="q {cls}" fill="none" stroke="{paint}" stroke-width="4.5" stroke-linecap="round" stroke-linejoin="round">{corner}'
                '<path d="M-13 -12V-5M13 -12V-5M1.500 -12V4H-3M-12 14C-5 20,5 20,12 14"/></g>')

    # The device: its button, the scan, the tick.
    pad = (f'<g transform="translate(60 60)"><rect width="150" height="184" rx="17" {scr} stroke-width="1.5"/>'
           f'<g transform="translate(75 78)">{glyph(c["dim"], "gl")}{glyph("url(#hot)", "go")}<rect class="q sc" x="-42" y="-2" width="84" height="4" rx="2" fill="url(#ln)"/>'
           f'<g class="q ck"><circle r="31" fill="{ok}"/><path d="M-13 1l9 9 17-19" fill="none" stroke="#fff" stroke-width="5.500" stroke-linecap="round" stroke-linejoin="round"/></g></g>'
           f'<g class="q bu"><rect x="16" y="140" width="118" height="26" rx="13" fill="url(#hot)"/><text x="75" y="157" text-anchor="middle" class="s" font-size="10.500" font-weight="650" fill="#fff">Sign In with Face ID</text></g></g>')

    # The way there, past the key.
    way = f'<path d="M222 150H556" stroke="{c["dim"]}" stroke-opacity=".4" stroke-width="2" stroke-dasharray="2 7" stroke-linecap="round"/>'
    for i in range(6):
        way += f'<circle class="q dt" cx="222" cy="150" r="4.500" fill="url(#hot)" style="animation-delay:{i * .17 - 9:.2f}s"/>'
    way += (f'<circle cx="389" cy="150" r="27" fill="{c["bg0"]}"/><circle cx="389" cy="150" r="27" {soft}/><circle class="q ky" cx="389" cy="150" r="27" fill="none" stroke="{a1}" stroke-width="2" stroke-opacity=".3"/>'
            f'<g fill="none" stroke="{c["ink"]}" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><circle cx="381" cy="150" r="6"/><path d="M387 150H402M397 150V156M402 150V155"/></g>')

    # The computer: its lock screen fills in, lifts, and there is the desktop.
    dots = "".join(f'<circle class="q fd" cx="{107 + i * 14}" cy="131" r="3.200" fill="#fff" style="animation-delay:{i * .17 - 9:.2f}s"/>' for i in range(6))
    pc = (f'<g transform="translate(566 60)"><path d="M112 176h60l7 22h-74z" {soft}/><rect width="284" height="176" rx="14" {scr} stroke-width="1.5"/><g clip-path="url(#scn)">'
          '<rect x="6" y="6" width="272" height="164" fill="url(#wall)"/>'
          '<g class="q wn"><rect x="28" y="24" width="142" height="88" rx="7" fill="#fff" fill-opacity=".93"/><rect x="40" y="38" width="62" height="6" rx="3" fill="#111827" fill-opacity=".55"/>'
          '<rect x="40" y="52" width="112" height="5" rx="2.500" fill="#111827" fill-opacity=".22"/><rect x="40" y="63" width="96" height="5" rx="2.500" fill="#111827" fill-opacity=".22"/><rect x="40" y="86" width="44" height="14" rx="7" fill="url(#hot)"/></g>'
          '<g class="q wn" style="animation-delay:.18s"><rect x="152" y="58" width="104" height="74" rx="7" fill="#fff" fill-opacity=".6"/><rect x="164" y="71" width="40" height="5" rx="2.500" fill="#111827" fill-opacity=".45"/></g>'
          '<rect x="92" y="149" width="100" height="14" rx="7" fill="#fff" fill-opacity=".55"/>' + "".join(f'<rect x="{103 + i * 16}" y="152" width="8" height="8" rx="2.500" fill="#111827" fill-opacity=".45"/>' for i in range(5)) +
          '<g class="q lk"><rect x="6" y="6" width="272" height="166" fill="url(#wall)"/><rect x="6" y="6" width="272" height="166" fill="#05070d" fill-opacity=".45"/>'
          '<text x="142" y="52" text-anchor="middle" class="s" font-size="32" font-weight="600" fill="#fff">9:41</text>'
          '<circle cx="142" cy="87" r="19" fill="#fff" fill-opacity=".25"/><circle cx="142" cy="82" r="6.500" fill="#fff" fill-opacity=".9"/><path d="M130 98a12 9.500 0 0 1 24 0z" fill="#fff" fill-opacity=".9"/>'
          f'<rect x="87" y="119" width="110" height="24" rx="12" fill="#fff" fill-opacity=".2" stroke="#fff" stroke-opacity=".5"/>{dots}</g></g></g>')

    b = ['<rect width="900" height="336" rx="20" fill="url(#bg)"/>'
         f'<rect x=".5" y=".5" width="899" height="335" rx="19.5" fill="none" stroke="{c["line"]}" stroke-opacity="{c["lo"]}"/>'
         f'<text x="28" y="38" class="s" font-size="16" font-weight="650" fill="{c["ink"]}">Your face opens your computer</text>'
         f'<text x="872" y="38" text-anchor="end" class="s" font-size="13" font-weight="650" fill="{a1 if theme == "dark" else a0}">Windows and Mac</text>', way, pad, pc]
    for x, cls, t, l in ((135, "s1", "Look at your iPad or iPhone", "Only your face opens the saved PIN"),
                         (389, "s2", "It travels encrypted", "From your device to your computer"),
                         (708, "s3", "And you're in", "Typed at the lock screen, and not kept there")):
        b.append(f'<g class="q {cls}"><text x="{x}" y="288" text-anchor="middle" class="s" font-size="14" font-weight="650" fill="{c["ink"]}">{t}</text>'
                 f'<text x="{x}" y="307" text-anchor="middle" class="s" font-size="12" fill="{c["dim"]}">{l}</text></g>')
    svg(f"faceid-{theme}.svg", 900, 336, "Sign in with Face ID: your iPad or iPhone recognises you, the saved PIN or password travels encrypted to your PC or Mac, and its lock screen opens",
        css, defs, "\n".join(b))


# accent from, to; the lock screen's wallpaper
FACE = ("#22d3ee", "#3b82f6", "#1d4ed8", "#3b82f6", "#67e8f9")
hero()
for theme, colours in THEMES.items():
    cards(theme, colours)
    faceid(theme, colours)
