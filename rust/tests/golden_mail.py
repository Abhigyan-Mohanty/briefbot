"""Writes golden_mail.json: raw mails and what Python's email package reads from them (mailin.rs must agree)."""
import base64, email, email.policy, json, quopri, random, sys
R = random.Random(11)
FROM = ["Alice <a@x.org>", "a@x.org", '"Doe, John" <j.d@x.org>', "=?utf-8?q?Jos=C3=A9_P?= <jp@x.org>", "=?UTF-8?B?SsO8cmdlbiBNw7xsbGVy?= <jm@x.org>",
        "Prof. Dr. Smith <s@x.org>", "<only@x.org>", "Bob (work) <b@x.org>", '"Quoted \\"Q\\" Name" <q@x.org>', "=?utf-8?q?A?= C <abc@x.org>",
        "International   Office\r\n <io@x.org>", "A <a@x.org>, B <b@x.org>", "noreply@github.com"]
SUBJ = ["Hello", "=?utf-8?q?R=C3=A9sum=C3=A9?=", "Re: =?iso-8859-1?Q?caf=E9?= today", "Long subject that is\r\n folded over lines", "=?utf-8?b?5pWw5a2m?=\r\n =?utf-8?b?IOWkp+WtpiBh?=",
        "Fee: Rs 4,500 = due", "=?windows-1252?Q?It=92s_5=80?=", "plain – utf8", "=?utf-8?q?a?= b =?utf-8?q?c?="]
TEXT = ["Hello\nworld\n", "Pay Rs 4,500 by Friday = ok\n\n> quoted\nOn Mon, X wrote:\n> old\n", "Zürich café – 5 €\n", "", "x" * 200 + " end\n", "tabs\tand trailing  \n.\n"]
HTML = ["<html><head><style>p{}</style></head><body><p>Hi &amp; bye</p><br>Zürich&nbsp;&#8217;s</body></html>", "<div>one</div><script>var a;</script>two"]
def leaf(sub, attach=False):
    t = R.choice(TEXT if sub == "plain" else HTML)
    cs = R.choice(["utf-8", "utf-8", "iso-8859-1", "windows-1252", "US-ASCII", None])
    try: b = t.encode(cs or "ascii")
    except UnicodeEncodeError: b = t.encode("utf-8"); cs = R.choice(["utf-8", cs])
    cte = R.choice(["7bit", "8bit", "quoted-printable", "base64", None])
    if cte == "quoted-printable": b = quopri.encodestring(b)
    if cte == "base64": b = base64.encodebytes(b)
    h = f"Content-Type: text/{sub}" + (R.choice([f'; charset="{cs}"', f"; charset={cs}; format=flowed"]) if cs else "") + "\r\n"
    if cte: h += f"Content-Transfer-Encoding: {cte}\r\n"
    if attach: h += 'Content-Disposition: attachment; filename="a.txt"\r\n'
    return h.encode() + b"\r\n" + b.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")
def multi(kind, parts, n):
    bd = f"=_b{n}_{R.randint(1, 99)}"
    out = f'Content-Type: multipart/{kind};\r\n boundary="{bd}"\r\n\r\npreamble\r\n'.encode()
    for p in parts: out += f"--{bd}\r\n".encode() + p + b"\r\n"
    return out + (b"" if R.random() < .1 else f"--{bd}--\r\n".encode() + R.choice([b"", b"epilogue\r\n"]))
def body():
    k = R.randint(0, 7)
    if k <= 1: return leaf("plain")
    if k == 2: return leaf("html")
    alt = lambda n: multi("alternative", [leaf("plain"), leaf("html")], n)
    if k == 3: return alt(1)
    if k == 4: return multi("mixed", [alt(2), leaf("plain", True)], 1)
    if k == 5: return multi("mixed", [leaf("plain", True), leaf("html")], 1)
    if k == 6: return multi("related", [leaf("html"), b"Content-Type: image/png\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n"], 1)
    return multi("report", [leaf("plain"), b"Content-Type: message/delivery-status\r\n\r\nStatus: 5.1.1\r\n", b"Content-Type: message/rfc822\r\n\r\nSubject: inner\r\n\r\nhi\r\n"], 1)
cases = []
for i in range(300):
    raw = f"From: {R.choice(FROM)}\r\nSubject: {R.choice(SUBJ)}\r\nMessage-ID: <{i}@x.org>\r\nMIME-Version: 1.0\r\n".encode() + body()
    m = email.message_from_bytes(raw, policy=email.policy.default)
    p = m.get_body(preferencelist=("plain", "html"))
    cases.append(dict(raw=base64.b64encode(raw).decode(), subject=str(m["Subject"]), body=p.get_content() if p else None, **{"from": str(m["From"])}))
json.dump(cases, open(sys.argv[1], "w"), ensure_ascii=False, indent=0)
