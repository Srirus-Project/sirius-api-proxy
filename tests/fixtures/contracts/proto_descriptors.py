"""A small compiler from .proto files to an encoded FileDescriptorSet.

The service compiles its protocol bundles with a Rust library and hashes the encoded result.
This is a second implementation of the same format, written from the Protocol Buffers language
and descriptor.proto documentation, so that `vectors.py` can state the fingerprints without
asking the code they check. It covers what the shipped bundles use: proto2 and proto3 files,
nested messages and enums, optional and repeated fields, extensions, services and options.
Anything else is an error, never a guess. Standard library only.
"""

import re
from pathlib import Path

TOKEN = re.compile(
    r"""\s+|//[^\n]*|/\*.*?\*/
    |(?P<string>"(?:[^"\\]|\\.)*")
    |(?P<word>\.?[A-Za-z_][\w.]*)
    |(?P<number>-?\d+)
    |(?P<symbol>[{}()\[\]=;,:<>])""",
    re.VERBOSE | re.DOTALL,
)
# FieldDescriptorProto.Type
SCALARS = {
    "double": 1, "float": 2, "int64": 3, "uint64": 4, "int32": 5, "fixed64": 6, "fixed32": 7,
    "bool": 8, "string": 9, "bytes": 12, "uint32": 13, "sfixed32": 15, "sfixed64": 16,
    "sint32": 17, "sint64": 18,
}
MESSAGE, ENUM = 11, 14
OPTIONAL, REQUIRED, REPEATED = 1, 2, 3
MAX_FIELD_END = 536870912  # exclusive end of `to max`


def varint(value):
    value &= (1 << 64) - 1
    out = bytearray()
    while value > 0x7F:
        out.append(value & 0x7F | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def number_field(tag, value):
    return varint(tag << 3) + varint(int(value))


def bytes_field(tag, value):
    value = value.encode() if isinstance(value, str) else value
    return varint(tag << 3 | 2) + varint(len(value)) + value


def lower_camel(name):
    head, *rest = name.split("_")
    return head + "".join(part[:1].upper() + part[1:] for part in rest)


class Parser:
    """Turns one file into plain dictionaries; names are resolved later."""

    def __init__(self, name, source):
        self.tokens = []
        at = 0
        while at < len(source):
            match = TOKEN.match(source, at)
            if match is None:
                raise ValueError(f"{name}: unexpected character at {at}")
            if match.lastgroup:
                self.tokens.append((match.lastgroup, match.group()))
            at = match.end()
        self.at = 0
        self.file = {
            "name": name, "syntax": "proto2", "package": "", "imports": [], "messages": [],
            "enums": [], "services": [], "extensions": [], "options": [],
        }

    def next(self, expected=None):
        kind, text = self.tokens[self.at]
        self.at += 1
        if expected is not None and text != expected:
            raise ValueError(f"{self.file['name']}: {text!r} instead of {expected!r}")
        return text if kind != "string" else text[1:-1]

    def accept(self, text):
        if self.tokens[self.at][1] == text:
            self.at += 1
            return True
        return False

    def parse(self):
        while self.at < len(self.tokens):
            word = self.next()
            if word == "syntax":
                self.next("=")
                self.file["syntax"] = self.next()
                self.next(";")
            elif word == "package":
                self.file["package"] = self.next()
                self.next(";")
            elif word == "import":
                self.file["imports"].append(self.next())
                self.next(";")
            elif word == "option":
                self.file["options"].append(self.option(";"))
            elif word == "message":
                self.file["messages"].append(self.message())
            elif word == "enum":
                self.file["enums"].append(self.enum())
            elif word == "service":
                self.file["services"].append(self.service())
            elif word == "extend":
                extendee = self.next()
                self.next("{")
                while not self.accept("}"):
                    self.file["extensions"].append(self.field(self.next(), extendee))
            else:
                raise ValueError(f"{self.file['name']}: unsupported statement {word!r}")
        return self.file

    def option(self, *ends):
        """`name = value`, `(extension.name) = value`; leaves a list separator in place."""
        extension = self.accept("(")
        name = self.next()
        if extension:
            self.next(")")
        self.next("=")
        value = self.aggregate() if self.accept("{") else self.next()
        if ends:
            self.next(*ends)
        return name, extension, value

    def aggregate(self):
        entries = []
        while not self.accept("}"):
            name = self.next()
            self.next(":")
            entries.append((name, False, self.next()))
        return entries

    def field(self, word, extendee=None):
        label = {"optional": OPTIONAL, "required": REQUIRED, "repeated": REPEATED}.get(word)
        kind = self.next() if label else word
        name = self.next()
        self.next("=")
        number = int(self.next())
        options = []
        if self.accept("["):
            while True:
                options.append(self.option())
                if not self.accept(","):
                    break
            self.next("]")
        self.next(";")
        return {
            "name": name, "number": number, "label": label or OPTIONAL, "type": kind,
            "options": options, "extendee": extendee,
            "proto3_optional": word == "optional" and self.file["syntax"] == "proto3",
        }

    def ranges(self):
        """Numbers and `a to b`, both ends included, or quoted names."""
        numbers, names = [], []
        while True:
            quoted = self.tokens[self.at][0] == "string"
            first = self.next()
            if quoted:
                names.append(first)
            else:
                last = self.next() if self.accept("to") else first
                numbers.append((int(first), None if last == "max" else int(last)))
            if not self.accept(","):
                break
        self.next(";")
        return numbers, names

    def message(self):
        out = {
            "name": self.next(), "fields": [], "messages": [], "enums": [], "ranges": [],
            "reserved": [], "reserved_names": [],
        }
        self.next("{")
        while not self.accept("}"):
            word = self.next()
            if word == "message":
                out["messages"].append(self.message())
            elif word == "enum":
                out["enums"].append(self.enum())
            elif word == "extensions":
                out["ranges"] += self.ranges()[0]
            elif word == "reserved":
                numbers, names = self.ranges()
                out["reserved"] += numbers
                out["reserved_names"] += names
            elif word in ("oneof", "map", "option", "extend", "group"):
                raise ValueError(f"{self.file['name']}: unsupported {word!r}")
            else:
                out["fields"].append(self.field(word))
        return out

    def enum(self):
        out = {"name": self.next(), "values": [], "reserved": [], "reserved_names": []}
        self.next("{")
        while not self.accept("}"):
            name = self.next()
            if name == "option":
                raise ValueError(f"{self.file['name']}: unsupported option in an enum")
            if name == "reserved":
                numbers, names = self.ranges()
                out["reserved"] += numbers
                out["reserved_names"] += names
                continue
            self.next("=")
            out["values"].append((name, int(self.next())))
            self.next(";")
        return out

    def service(self):
        out = {"name": self.next(), "methods": []}
        self.next("{")
        while not self.accept("}"):
            self.next("rpc")
            method = {"name": self.next(), "options": []}
            self.next("(")
            method["input"] = self.next()
            self.next(")")
            self.next("returns")
            self.next("(")
            method["output"] = self.next()
            self.next(")")
            if self.accept("{"):
                while not self.accept("}"):
                    self.next("option")
                    method["options"].append(self.option(";"))
            else:
                self.next(";")
            out["methods"].append(method)
        return out


class Compiler:
    def __init__(self, sources):
        self.sources = sources
        self.files = []
        self.messages, self.enums, self.extensions = {}, {}, {}
        for name in sorted(sources):
            self.add(name)

    def add(self, name):
        """Imports come before the file that names them."""
        if any(file["name"] == name for file in self.files):
            return
        file = Parser(name, self.sources[name]).parse()
        for imported in file["imports"]:
            self.add(imported)
        self.files.append(file)
        prefix = f".{file['package']}"
        self.index(prefix, file)
        for field in file["extensions"]:
            self.extensions[f"{file['package']}.{field['name']}"] = field

    def index(self, prefix, scope):
        for enum in scope["enums"]:
            self.enums[f"{prefix}.{enum['name']}"] = dict(enum["values"])
        for message in scope["messages"]:
            name = f"{prefix}.{message['name']}"
            self.messages[name] = {field["name"]: field for field in message["fields"]}
            self.index(name, message)

    def encode(self):
        return b"".join(bytes_field(1, self.file(file)) for file in self.files)

    def options(self, message, options):
        """Encodes option assignments as `message`, using its definition in descriptor.proto."""
        out = []
        for name, extension, value in options:
            field = self.extensions[name] if extension else self.messages[message][name]
            kind, tag = field["type"], field["number"]
            if kind in self.messages:
                encoded = bytes_field(tag, self.options(kind, value))
            elif kind in self.enums:
                encoded = number_field(tag, self.enums[kind][value])
            elif kind == "bool":
                encoded = number_field(tag, {"true": 1, "false": 0}[value])
            elif kind == "string":
                encoded = bytes_field(tag, value)
            else:
                raise ValueError(f"unsupported option type {kind}")
            out.append((tag, encoded))
        # Fields in number order; repeated values keep the order of the source.
        return b"".join(encoded for _, encoded in sorted(out, key=lambda item: item[0]))

    def field(self, field, oneofs):
        out = bytes_field(1, field["name"])
        if field["extendee"]:
            out += bytes_field(2, field["extendee"])
        out += number_field(3, field["number"]) + number_field(4, field["label"])
        kind = field["type"]
        if kind in SCALARS:
            out += number_field(5, SCALARS[kind])
        elif kind in self.messages:
            out += number_field(5, MESSAGE) + bytes_field(6, kind)
        elif kind in self.enums:
            out += number_field(5, ENUM) + bytes_field(6, kind)
        else:
            raise ValueError(f"unknown type {kind}")
        options = [option for option in field["options"] if option[0] != "default"]
        for name, _, value in field["options"]:
            if name == "default":
                out += bytes_field(7, value)
        if options:
            out += bytes_field(8, self.options(".google.protobuf.FieldOptions", options))
        if field["proto3_optional"]:
            out += number_field(9, len(oneofs))
            oneofs.append(f"_{field['name']}")
        out += bytes_field(10, lower_camel(field["name"]))
        if field["proto3_optional"]:
            out += number_field(17, 1)
        return out

    def message(self, message):
        oneofs = []
        out = bytes_field(1, message["name"])
        out += b"".join(bytes_field(2, self.field(f, oneofs)) for f in message["fields"])
        out += b"".join(bytes_field(3, self.message(m)) for m in message["messages"])
        out += b"".join(bytes_field(4, self.enum(e)) for e in message["enums"])
        for tag, ranges in ((5, message["ranges"]), (9, message["reserved"])):
            encoded = b""
            for first, last in ranges:
                end = MAX_FIELD_END if last is None else last + 1
                encoded += bytes_field(tag, number_field(1, first) + number_field(2, end))
            out += encoded
            if tag == 5:
                out += b"".join(bytes_field(8, bytes_field(1, name)) for name in oneofs)
        out += b"".join(bytes_field(10, name) for name in message["reserved_names"])
        return out

    def enum(self, enum):
        out = bytes_field(1, enum["name"])
        for name, number in enum["values"]:
            out += bytes_field(2, bytes_field(1, name) + number_field(2, number))
        # Unlike the ranges of a message, the end of an enum range is inclusive.
        for first, last in enum["reserved"]:
            out += bytes_field(4, number_field(1, first) + number_field(2, last))
        out += b"".join(bytes_field(5, name) for name in enum["reserved_names"])
        return out

    def service(self, service):
        out = bytes_field(1, service["name"])
        for method in service["methods"]:
            value = bytes_field(1, method["name"])
            value += bytes_field(2, method["input"]) + bytes_field(3, method["output"])
            if method["options"]:
                encoded = self.options(".google.protobuf.MethodOptions", method["options"])
                value += bytes_field(4, encoded)
            out += bytes_field(2, value)
        return out

    def file(self, file):
        out = bytes_field(1, file["name"]) + bytes_field(2, file["package"])
        out += b"".join(bytes_field(3, name) for name in file["imports"])
        out += b"".join(bytes_field(4, self.message(m)) for m in file["messages"])
        out += b"".join(bytes_field(5, self.enum(e)) for e in file["enums"])
        out += b"".join(bytes_field(6, self.service(s)) for s in file["services"])
        out += b"".join(bytes_field(7, self.field(f, [])) for f in file["extensions"])
        if file["options"]:
            encoded = self.options(".google.protobuf.FileOptions", file["options"])
            out += bytes_field(8, encoded)
        if file["syntax"] != "proto2":
            out += bytes_field(12, file["syntax"])
        return out


def descriptor_set(root):
    """The encoded FileDescriptorSet of every .proto file below `root`."""
    root = Path(root)
    sources = {
        path.relative_to(root).as_posix(): path.read_text(encoding="utf-8").replace("\r\n", "\n")
        for path in root.rglob("*.proto")
    }
    return Compiler(sources).encode()
