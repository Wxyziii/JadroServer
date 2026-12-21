"""Unpacks ARK: Survival Evolved mods, as the game's own launcher does.

Usage: ark_mods.py WORKSHOP_CONTENT MODS ID...
The Workshop delivers each file as chunks of zlib data (`name.z`); the game reads them unpacked in
`Content/Mods/ID`, next to an `ID.mod` file made from the mod's own info files. Each mod is
unpacked beside its place and moved there in one step, so a failure leaves the old one working.
Prints one line per mod: `ok ID` or `failed ID reason`.
"""
import os
import shutil
import struct
import sys
import zlib

MAGIC = 2653586369
LARGEST = 4 << 30
CHUNK = 16 << 20


def unpack(source, target):
    with open(source, "rb") as data, open(target, "wb") as out:
        head = data.read(32)
        if len(head) != 32:
            raise ValueError("a file is cut short")
        magic, _, _, size = struct.unpack("<4q", head)
        if magic != MAGIC or not 0 <= size <= LARGEST:
            raise ValueError("a file isn't in the Workshop's format")
        chunks, total = [], 0
        while total < size:
            pair = data.read(16)
            if len(pair) != 16:
                raise ValueError("a file is cut short")
            packed, plain = struct.unpack("<2q", pair)
            if not (0 < packed <= CHUNK and 0 < plain <= CHUNK):
                raise ValueError("a file's chunks are invalid")
            chunks.append((packed, plain))
            total += plain
        if total != size:
            raise ValueError("a file's size doesn't match")
        for packed, plain in chunks:
            stream = zlib.decompressobj()
            text = stream.decompress(data.read(packed), plain + 1)
            if len(text) != plain:
                raise ValueError("a chunk doesn't unpack to its size")
            out.write(text)


def map_names(info):
    """`mod.info`: the mod's name, then the maps it holds, each as a length and text."""
    def text(at):
        (size,) = struct.unpack_from("<i", info, at)
        if not 0 <= size <= 4096 or at + 4 + size > len(info):
            raise ValueError("mod.info is invalid")
        return info[at : at + 4 + size], at + 4 + size

    _, at = text(0)
    (count,) = struct.unpack_from("<i", info, at)
    if not 0 <= count <= 1000:
        raise ValueError("mod.info is invalid")
    at += 4
    names = b""
    for _ in range(count):
        name, at = text(at)
        names += name
    return count, names


def mod_file(ident, folder):
    with open(os.path.join(folder, "mod.info"), "rb") as file:
        count, names = map_names(file.read())
    head = struct.pack("<2I", ident & 0xFFFFFFFF, ident >> 32)
    head += struct.pack("<I", 8) + b"ModName\0" + struct.pack("<I", 1) + b"\0"
    head += struct.pack("<I", count) + names + b"\x33\xff\x22\xff\x02\x00\x00\x00\x01"
    meta = os.path.join(folder, "modmeta.info")
    if os.path.isfile(meta):
        with open(meta, "rb") as file:
            return head + file.read()
    return head + struct.pack("<2I", 1, 8) + b"ModType\0" + struct.pack("<I", 2) + b"1\0"


def install(content, mods, ident):
    source = os.path.join(content, ident)
    for branch in ("WindowsNoEditor", "LinuxNoEditor"):
        if os.path.isfile(os.path.join(source, branch, "mod.info")):
            source = os.path.join(source, branch)
            break
    else:
        raise ValueError("this Workshop item isn't a mod")
    fresh, old = (os.path.join(mods, f".jadro-{kind}-{ident}") for kind in ("new", "old"))
    place = os.path.join(mods, ident)
    for folder in (fresh, old):
        shutil.rmtree(folder, ignore_errors=True)
    os.makedirs(fresh)
    for root, folders, files in os.walk(source, followlinks=False):
        inside = os.path.join(fresh, os.path.relpath(root, source))
        os.makedirs(inside, exist_ok=True)
        for name in files:
            path = os.path.join(root, name)
            if os.path.islink(path) or name.endswith(".z.uncompressed_size"):
                continue
            if name.endswith(".z"):
                unpack(path, os.path.join(inside, name[:-2]))
            else:
                shutil.copyfile(path, os.path.join(inside, name))
    data = mod_file(int(ident), fresh)
    with open(os.path.join(mods, f".jadro-{ident}.mod"), "wb") as file:
        file.write(data)
    if os.path.isdir(place):
        os.rename(place, old)
    os.rename(fresh, place)
    os.replace(os.path.join(mods, f".jadro-{ident}.mod"), os.path.join(mods, f"{ident}.mod"))
    shutil.rmtree(old, ignore_errors=True)


def main():
    content, mods, idents = sys.argv[1], sys.argv[2], sys.argv[3:]
    os.makedirs(mods, exist_ok=True)
    for ident in idents:
        try:
            install(content, mods, ident)
            print("ok", ident)
        except (OSError, ValueError, struct.error, zlib.error) as error:
            shutil.rmtree(os.path.join(mods, f".jadro-new-{ident}"), ignore_errors=True)
            print("failed", ident, " ".join(str(error).split())[:200])


main()
