"""SpectrumDeck v1.1 catalog compiler and defensive host reference decoder.

No third-party dependencies for catalog compilation/decoding (Pillow used only by quantize_cover_image).
Firmware must port the bounds checks before use. Paths are relative to one caller-selected Assets root.
"""
import argparse
import hashlib
import json
import re
import struct
import unicodedata
import uuid
import zlib
from pathlib import Path, PurePosixPath

HEADER = struct.Struct('<8sHH9IHH3I')
GAME = struct.Struct('<16s4IHHIIHHII8s')
RELEASE = struct.Struct('<32sIIHH7I8s')
NAV_HEADER = struct.Struct('<4s27I32I8s')
CTL_HEADER = struct.Struct('<4sIHHI')
CTL_BIND = struct.Struct('<4B')
CTL_SCHEME = struct.Struct('<12s' + '4B' * 10)
CTL_MACRO_STEP = struct.Struct('<4B')
CTL_RADIAL_SLOT = struct.Struct('<4B8s')
CTL_ENTRY_BYTES = 256
ART_HEADER = struct.Struct('<8sHH4H5I')
TILE = struct.Struct('<4s4HI')
FLAG_V11_NAV = 1
FLAG_V12_CTL = 2
INVALID_U32 = 0xffffffff
TILE_V10_BYTES = TILE.size + 8320
TILE_V11_BYTES = TILE.size + 672 + 8320
FORMATS = {'fixture': 0, 'tap': 1, 'tzx': 2, 'z80': 3, 'sna': 4,
           'dsk': 5, 'trd': 6, 'vhd': 7, 'szx': 8}
MODELS = {'48k': 1, '128k': 2, 'pentagon': 3}
MAX_BYTES = 64 * 1024 * 1024
MAX_GAMES = 100_000
MAX_TEXT = 4096
FW_FULL_PATH_MAX = 255
FW_ROOT_PREFIXES = ('common/', 'alfatreze.SpectrumDeck/')
FW_ROOT_REL_PATH_MAX = FW_FULL_PATH_MAX - len('/Assets/spectrumdeck/')
FW_COMMON_REL_PATH_MAX = FW_FULL_PATH_MAX - len('/Assets/spectrumdeck/common/')
CRC = lambda data: zlib.crc32(data) & 0xffffffff


def require(condition, message):
    if not condition:
        raise ValueError(message)


def integer(value, name, maximum=0xffffffff):
    require(type(value) is int and 0 <= value <= maximum, f'{name}: invalid integer')
    return value


def text(value, name, maximum=MAX_TEXT):
    require(isinstance(value, str) and '\0' not in value, f'{name}: invalid text')
    raw = value.encode('utf-8')
    require(len(raw) <= maximum, f'{name}: text too long')
    return raw


def relative_path(value):
    max_len = (
        FW_ROOT_REL_PATH_MAX
        if isinstance(value, str) and value.startswith(FW_ROOT_PREFIXES)
        else FW_COMMON_REL_PATH_MAX
    )
    text(value, 'path', max_len)
    require(value and '\\' not in value and ':' not in value, 'unsafe path')
    parts = value.split('/')
    require(all(p not in ('', '.', '..') for p in parts), 'unsafe path')
    require(not PurePosixPath(value).is_absolute(), 'absolute path')
    require(not any(ord(c) < 32 or ord(c) == 127 for c in value), 'control character in path')
    try:
        value.encode('cp437')
    except UnicodeEncodeError as exc:
        raise ValueError('non-CP437 path') from exc
    return value


def asset(root, name):
    name = relative_path(name)
    target = (root / name).resolve()
    require(target.is_relative_to(root.resolve()), 'asset escapes Assets root')
    require(target.is_file(), f'missing asset: {name}')
    return target


def keys(value, required, optional=()):
    require(isinstance(value, dict), 'expected object')
    require(set(required) <= value.keys(), f'missing keys: {set(required) - value.keys()}')
    require(value.keys() <= set(required) | set(optional), 'unknown authoring field')


def sort_alias(title):
    return ''.join(c for c in unicodedata.normalize('NFKD', title)
                   if not unicodedata.combining(c)).casefold()


_SUFFIX_PARENS_RE = re.compile(r'(?:\s*[\(\[][^\)\]]*[\)\]])+\s*$')
_SUFFIX_SIDE_PART_RE = re.compile(r'\s*[-–:]?\s*\b(?:side\s+[a-z0-9]+|part\s+\d+)\s*$', re.IGNORECASE)
_NON_ALNUM_RE = re.compile(r'[^a-z0-9]')

PRESET_SCHEMES = {
    0: ('Kempston', [
        {'kind': 'kempston', 'code': 3}, {'kind': 'kempston', 'code': 2},
        {'kind': 'kempston', 'code': 1}, {'kind': 'kempston', 'code': 0},
        {'kind': 'kempston', 'code': 4}, {'kind': 'kempston', 'code': 5},
        {'kind': 'zx', 'code': 20}, {'kind': 'zx', 'code': 36},
        {'kind': 'radial'}, {'kind': 'zx', 'code': 35},
    ]),
    1: ('Sinclair 1', [
        {'kind': 'zx', 'code': 21}, {'kind': 'zx', 'code': 22},
        {'kind': 'zx', 'code': 24}, {'kind': 'zx', 'code': 23},
        {'kind': 'zx', 'code': 20}, {'kind': 'zx', 'code': 30},
        {'kind': 'zx', 'code': 15}, {'kind': 'zx', 'code': 16},
        {'kind': 'radial'}, {'kind': 'zx', 'code': 35},
    ]),
    2: ('Sinclair 2', [
        {'kind': 'zx', 'code': 18}, {'kind': 'zx', 'code': 17},
        {'kind': 'zx', 'code': 15}, {'kind': 'zx', 'code': 16},
        {'kind': 'zx', 'code': 19}, {'kind': 'zx', 'code': 30},
        {'kind': 'zx', 'code': 24}, {'kind': 'zx', 'code': 23},
        {'kind': 'radial'}, {'kind': 'zx', 'code': 35},
    ]),
    3: ('Cursor', [
        {'kind': 'zx', 'code': 23}, {'kind': 'zx', 'code': 24},
        {'kind': 'zx', 'code': 19}, {'kind': 'zx', 'code': 22},
        {'kind': 'zx', 'code': 20}, {'kind': 'zx', 'code': 30},
        {'kind': 'zx', 'code': 15}, {'kind': 'zx', 'code': 16},
        {'kind': 'radial'}, {'kind': 'zx', 'code': 35},
    ]),
    4: ('QAOP+Space', [
        {'kind': 'zx', 'code': 10}, {'kind': 'zx', 'code': 5},
        {'kind': 'zx', 'code': 26}, {'kind': 'zx', 'code': 25},
        {'kind': 'zx', 'code': 35}, {'kind': 'zx', 'code': 30},
        {'kind': 'zx', 'code': 20}, {'kind': 'zx', 'code': 37},
        {'kind': 'radial'}, {'kind': 'zx', 'code': 35},
    ]),
}

_DEFAULT_PRESET_RADIAL = [
    {'label': 'KEY 1', 'bind': {'kind': 'zx', 'behavior': 'pulse', 'code': 15}},
    {'label': 'KEY 2', 'bind': {'kind': 'zx', 'behavior': 'pulse', 'code': 16}},
    {'label': 'SPACE', 'bind': {'kind': 'zx', 'behavior': 'pulse', 'code': 35}},
    {'label': 'ENTER', 'bind': {'kind': 'zx', 'behavior': 'pulse', 'code': 30}},
]


def normalize_title(title):
    """Deterministic title normalization shared by ZXDB import and catalog lookup."""
    s = ''.join(c for c in unicodedata.normalize('NFKD', title)
                if not unicodedata.combining(c)).lower().strip()
    while True:
        prev = s
        s = _SUFFIX_PARENS_RE.sub('', s).strip()
        s = _SUFFIX_SIDE_PART_RE.sub('', s).strip()
        if s == prev:
            break
    if s.startswith('the '):
        s = s[4:].strip()
    elif s.startswith('a '):
        s = s[2:].strip()
    return _NON_ALNUM_RE.sub('', s)


def _preset_ctl_entry(primary_preset, secondary_preset=255):
    require(primary_preset in PRESET_SCHEMES, f'invalid primary preset: {primary_preset}')
    schemes = [{'name': PRESET_SCHEMES[primary_preset][0],
                'bindings': PRESET_SCHEMES[primary_preset][1]}]
    if secondary_preset != 255 and secondary_preset != primary_preset and secondary_preset in PRESET_SCHEMES:
        schemes.append({'name': PRESET_SCHEMES[secondary_preset][0],
                        'bindings': PRESET_SCHEMES[secondary_preset][1]})
    return {'defaultScheme': 0, 'schemes': schemes, 'radial': _DEFAULT_PRESET_RADIAL}


def load_controls_db(path):
    """Load curated-overrides.json and/or zxdb-controls.v1.tsv from a file, directory, or 'auto'."""
    if isinstance(path, tuple) and len(path) == 2:
        return path
    p = (Path(__file__).resolve().parents[1] / 'assets/controls') if str(path) == 'auto' else Path(path)
    require(p.exists(), f'controls db not found: {p}')
    curated, zxdb = {}, {}
    json_path = p / 'curated-overrides.json' if p.is_dir() else (p if p.suffix == '.json' else None)
    tsv_path = p / 'zxdb-controls.v1.tsv' if p.is_dir() else (p if p.suffix == '.tsv' else None)
    if json_path and json_path.is_file():
        doc = json.loads(json_path.read_text(encoding='utf-8'))
        for key, entry in doc.get('games', {}).items():
            ctl = entry.get('controls')
            if ctl is None:
                continue
            for candidate in [key, entry.get('title', ''), *entry.get('aliases', [])]:
                norm = normalize_title(candidate) if candidate else ''
                if norm and norm not in curated:
                    curated[norm] = ctl
    if tsv_path and tsv_path.is_file():
        for raw in tsv_path.read_text(encoding='utf-8').splitlines():
            line = raw.strip()
            if not line or line.startswith('#') or line.startswith('norm_title\t'):
                continue
            parts = line.split('\t')
            if len(parts) < 3:
                continue
            norm, p1, p2 = parts[0], int(parts[1]), int(parts[2])
            if norm and norm not in zxdb:
                zxdb[norm] = (p1, p2)
    return curated, zxdb


def resolve_controls_for_title(title, controls_db):
    """Resolve CTL1 controls for a game title from (curated, zxdb) DB."""
    if controls_db is None:
        return None
    curated, zxdb = load_controls_db(controls_db)
    norm = normalize_title(title)
    if not norm:
        return None
    if norm in curated:
        return curated[norm]
    if norm in zxdb:
        return _preset_ctl_entry(*zxdb[norm])
    return None


def _az_bucket(title):
    alias = sort_alias(title)
    if alias and 'a' <= alias[0] <= 'z':
        return ord(alias[0]) - ord('a') + 1
    return 0


def quantize_cover_image(image):
    """Aspect-preserve and median-cut + Floyd-Steinberg quantize into 224 colors (32..255)."""
    from PIL import Image
    rgb = image.convert('RGB')
    require(rgb.width > 0 and rgb.height > 0, 'empty cover image')
    scale = min(80.0 / rgb.width, 104.0 / rgb.height)
    tw = max(1, min(80, int(rgb.width * scale + 0.5)))
    th = max(1, min(104, int(rgb.height * scale + 0.5)))
    resized = rgb.resize((tw, th), Image.Resampling.LANCZOS) if (rgb.width, rgb.height) != (tw, th) else rgb
    quant = resized.quantize(colors=224, method=Image.Quantize.MEDIANCUT, dither=Image.Dither.FLOYDSTEINBERG)
    raw_pal = quant.getpalette() or []
    pal672 = bytearray(672)
    nbytes = min(672, len(raw_pal))
    pal672[:nbytes] = bytes(raw_pal[:nbytes])
    pixels = bytes(32 + p for p in quant.tobytes())
    require(len(pixels) == tw * th and all(32 <= b <= 255 for b in pixels), 'quantize bounds error')
    return tw, th, bytes(pal672), pixels


def _pack_binding(b):
    if isinstance(b, dict):
        keys(b, ('kind',), ('behavior', 'code', 'flags'))
        kind_map = {'none': 0, 'zx': 1, 'kempston': 2, 'layer': 3, 'radial': 4, 'macro': 5}
        behav_map = {'hold': 0, 'pulse': 1, 'toggle': 2}
        k = kind_map[b['kind']] if isinstance(b['kind'], str) else integer(b['kind'], 'bind.kind', 5)
        bv_raw = b.get('behavior', 0)
        bv = behav_map[bv_raw] if isinstance(bv_raw, str) else integer(bv_raw, 'bind.behavior', 2)
        code = integer(b.get('code', 0), 'bind.code', 255)
        fl = integer(b.get('flags', 0), 'bind.flags', 3)
        if k == 1:
            require(code < 40, 'bind.code: ZX key >= 40')
        elif k == 2:
            require(code < 6, 'bind.code: Kempston >= 6')
        return (k, bv, code, fl)
    require(isinstance(b, (list, tuple)) and len(b) == 4, 'binding must be dict or 4-tuple')
    return tuple(integer(x, 'bind', 255) for x in b)


def _fixed_ascii(value, size, field):
    raw = text(value, field, size - 1)
    return raw + bytes(size - len(raw))


def _pack_ctl_entry(game_idx, ctl):
    keys(ctl, ('schemes',), ('defaultScheme', 'layerBinds', 'macro', 'radial'))
    schemes = ctl['schemes']
    require(isinstance(schemes, list) and 1 <= len(schemes) <= 2, 'ctl.schemes must have 1..2 items')
    def_scheme = integer(ctl.get('defaultScheme', 0), 'ctl.defaultScheme', len(schemes) - 1)
    radial = ctl.get('radial', [])
    require(isinstance(radial, list) and len(radial) <= 8, 'ctl.radial must have 0..8 items')
    macro = ctl.get('macro', [])
    require(isinstance(macro, list) and len(macro) <= 4, 'ctl.macro must have 0..4 steps')
    layer = ctl.get('layerBinds', [])
    require(isinstance(layer, list) and len(layer) <= 4, 'ctl.layerBinds must have 0..4 items')

    out = bytearray(CTL_ENTRY_BYTES)
    struct.pack_into('<I4B', out, 0, game_idx, len(schemes), def_scheme, len(radial), len(macro))
    for si, sc in enumerate(schemes):
        keys(sc, ('name', 'bindings'), ())
        binds = sc['bindings']
        require(isinstance(binds, list) and len(binds) == 10, 'scheme.bindings must have 10 items')
        flat = [x for b in binds for x in _pack_binding(b)]
        CTL_SCHEME.pack_into(out, 8 + si * 52, _fixed_ascii(sc['name'], 12, 'scheme.name'), *flat)
    for li, lb in enumerate(layer):
        CTL_BIND.pack_into(out, 112 + li * 4, *_pack_binding(lb))
    for mi, st in enumerate(macro):
        keys(st, ('code',), ('flags', 'holdMs', 'gapMs'))
        code = integer(st['code'], 'macro.code', 39)
        fl = integer(st.get('flags', 0), 'macro.flags', 3)
        hold = max(1, min(255, integer(st.get('holdMs', 100), 'macro.holdMs', 2550) // 10))
        gap = min(255, integer(st.get('gapMs', 80), 'macro.gapMs', 2550) // 10)
        CTL_MACRO_STEP.pack_into(out, 128 + mi * 4, code, fl, hold, gap)
    for ri, sl in enumerate(radial):
        keys(sl, ('label', 'bind'), ())
        kb = _pack_binding(sl['bind'])
        CTL_RADIAL_SLOT.pack_into(out, 144 + ri * 12, *kb, _fixed_ascii(sl['label'], 8, 'radial.label'))
    return bytes(out)


def _unpack_ctl_entry(buf, ng):
    gidx, sc_cnt, def_sc, rad_cnt, mac_len = struct.unpack_from('<I4B', buf, 0)
    require(gidx < ng and 1 <= sc_cnt <= 2 and def_sc < sc_cnt and rad_cnt <= 8 and mac_len <= 4,
            'invalid CTL1 entry header')
    require(buf[240:256] == bytes(16), 'nonzero CTL1 entry reserved bytes')
    schemes = []
    for si in range(sc_cnt):
        raw_name, *flat = CTL_SCHEME.unpack_from(buf, 8 + si * 52)
        name = raw_name.split(b'\0', 1)[0].decode('utf-8', errors='strict')
        binds = [list(flat[i * 4:(i + 1) * 4]) for i in range(10)]
        schemes.append({'name': name, 'bindings': binds})
    layer = [list(CTL_BIND.unpack_from(buf, 112 + li * 4)) for li in range(4)]
    macro = []
    for mi in range(mac_len):
        c, fl, h, g = CTL_MACRO_STEP.unpack_from(buf, 128 + mi * 4)
        require(c < 40 and fl <= 3, 'invalid CTL1 macro step')
        macro.append({'code': c, 'flags': fl, 'holdMs': h * 10, 'gapMs': g * 10})
    radial = []
    for ri in range(rad_cnt):
        k, bv, c, fl, raw_lbl = CTL_RADIAL_SLOT.unpack_from(buf, 144 + ri * 12)
        lbl = raw_lbl.split(b'\0', 1)[0].decode('utf-8', errors='strict')
        radial.append({'label': lbl, 'bind': [k, bv, c, fl]})
    return {'gameIndex': gidx, 'defaultScheme': def_sc, 'schemes': schemes,
            'layerBinds': layer, 'macro': macro, 'radial': radial}


def compile_catalog(manifest, root, allow_fixtures=False, artwork=None, minor=1, controls_db=None):
    loaded_controls_db = load_controls_db(controls_db) if controls_db is not None else None
    keys(manifest, ('schemaVersion', 'generation', 'games'), ('collections',))
    require(type(manifest['schemaVersion']) is int and manifest['schemaVersion'] == 1,
            'unsupported authoring version')
    require(minor in (0, 1, 2), 'unsupported target minor')
    generation = integer(manifest['generation'], 'generation')
    games = manifest['games']
    require(isinstance(games, list) and len(games) <= MAX_GAMES, 'invalid game count')
    collections = manifest.get('collections')
    if collections is not None:
        require(isinstance(collections, list) and len(collections) <= 32, 'invalid collections list')
        for item in collections:
            require(len(text(item, 'collection', 64)) > 0, 'empty collection name')

    tile_bytes = TILE_V10_BYTES
    if artwork is not None:
        require(len(artwork) >= ART_HEADER.size, 'short artwork header')
        art_minor = ART_HEADER.unpack_from(artwork)[2]
        require(art_minor in (0, 1), 'unsupported artwork minor')
        tile_bytes = TILE_V11_BYTES if art_minor == 1 else TILE_V10_BYTES

    strings = bytearray()
    interned = {}

    def intern(value):
        raw = text(value, 'string')
        if value not in interned:
            interned[value] = len(strings)
            strings.extend(raw + b'\0')
        return interned[value]

    game_records, release_records, seen_games, seen_hashes, ctl_entries = [], [], set(), set(), []
    az_jump = [INVALID_U32] * 27
    for idx, game in enumerate(games):
        keys(game, ('id', 'title', 'details', 'releases'),
             ('defaultRelease', 'collectionMask', 'coverTile', 'controls'))
        ctl = game.get('controls')
        if ctl is None and loaded_controls_db is not None:
            ctl = resolve_controls_for_title(game['title'], loaded_controls_db)
        if ctl is not None:
            require(minor >= 2, 'controls metadata requires v1.2 (minor=2)')
            ctl_entries.append(_pack_ctl_entry(idx, ctl))
        identity = uuid.UUID(game['id']).bytes
        require(identity not in seen_games, 'duplicate game ID')
        seen_games.add(identity)
        title = game['title']
        require(text(title, 'title', 255), 'empty title')
        bucket = _az_bucket(title)
        if az_jump[bucket] == INVALID_U32:
            az_jump[bucket] = idx
        detail = text(game['details'], 'details')
        releases = game['releases']
        require(isinstance(releases, list) and 0 < len(releases) <= 65535, 'invalid releases')
        first = len(release_records)
        default = integer(game.get('defaultRelease', 0), 'default release', len(releases)-1)
        for release in releases:
            keys(release, ('path', 'format', 'model', 'label', 'sha256'), ())
            require(release['format'] in FORMATS and release['model'] in MODELS, 'unknown format/model')
            require(allow_fixtures or release['format'] != 'fixture', 'fixture media requires --allow-fixtures')
            path = asset(root, release['path'])
            length = path.stat().st_size
            require(0 < length <= 0xffffffff, 'empty or >4 GB media')
            with path.open('rb') as stream:
                digest = hashlib.file_digest(stream, 'sha256').digest()
            require(digest.hex() == release['sha256'], 'media digest mismatch')
            require(digest not in seen_hashes, 'duplicate release hash')
            seen_hashes.add(digest)
            # No automatic recipe, dependencies or compatibility claim in this compiler.
            release_records.append(RELEASE.pack(digest, intern(relative_path(release['path'])),
                length, FORMATS[release['format']], MODELS[release['model']],
                0, 0, 0, 0, 0, 0, intern(release['label']), bytes(8)))
        cover = game.get('coverTile')
        art_offset = art_length = 0
        if cover is not None:
            integer(cover, 'cover tile', (MAX_BYTES-ART_HEADER.size-768)//tile_bytes-1)
            art_offset = ART_HEADER.size + 768 + cover * tile_bytes
            art_length = tile_bytes
        game_records.append(GAME.pack(identity, intern(title), intern(sort_alias(title)),
            intern(game['details']), first, len(releases), 0, art_offset, art_length,
            default, 0, integer(game.get('collectionMask', 0), 'collection mask'), len(detail), bytes(8)))

    nav_blob = b''
    ctl_blob = b''
    flags = 0
    if minor >= 1:
        col_offsets = [INVALID_U32] * 32
        if collections:
            for bit, name in enumerate(collections):
                col_offsets[bit] = intern(name)
        nav_blob = NAV_HEADER.pack(b'NAV1', *az_jump, *col_offsets, bytes(8))
        flags |= FLAG_V11_NAV
    if minor >= 2:
        ctl_blob = CTL_HEADER.pack(b'CTL1', len(ctl_entries), CTL_ENTRY_BYTES, 1, 0) + b''.join(ctl_entries)
        flags |= FLAG_V12_CTL

    game_offset = HEADER.size
    release_offset = game_offset + len(game_records) * GAME.size
    string_offset = release_offset + len(release_records) * RELEASE.size
    payload = b''.join(game_records + release_records) + strings + nav_blob + ctl_blob
    require(len(payload) + HEADER.size <= MAX_BYTES, 'catalog exceeds v1 size bound')
    fields = [b'SDEKIDX1', 1, minor, HEADER.size, HEADER.size+len(payload), generation,
              len(games), len(release_records), game_offset, release_offset, string_offset,
              len(strings), GAME.size, RELEASE.size, CRC(payload), 0, flags]
    fields[-2] = CRC(HEADER.pack(*fields))
    data = HEADER.pack(*fields) + payload
    decoded = decode_catalog(data)
    require(artwork is not None or not any(g['artLength'] for g in decoded['games']),
            'cover references require an artwork container')
    if artwork is not None:
        decode_artwork(artwork, decoded)
    return data


def decode_catalog(data):
    require(HEADER.size <= len(data) <= MAX_BYTES, 'invalid catalog length')
    (magic, major, minor, hb, total, generation, ng, nr, go, ro, so, ns,
     gs, rs, payload_crc, header_crc, flags) = HEADER.unpack_from(data)
    require(magic == b'SDEKIDX1' and major == 1, 'unsupported catalog')
    require(hb == 64 and total == len(data), 'invalid header')
    valid_flags = (flags == 0) or (minor == 1 and flags == FLAG_V11_NAV) or (minor >= 2 and (flags & ~(FLAG_V11_NAV | FLAG_V12_CTL)) == 0)
    require(valid_flags, 'unknown flags')
    header = bytearray(data[:hb])
    struct.pack_into('<I', header, 56, 0)
    require(CRC(header) == header_crc and CRC(data[hb:]) == payload_crc, 'catalog CRC mismatch')
    require(ng <= MAX_GAMES and nr <= MAX_GAMES * 16, 'record count exceeds bounds')
    require(gs >= GAME.size and rs >= RELEASE.size, 'short record stride')
    nav_bytes = NAV_HEADER.size if (flags & FLAG_V11_NAV) else 0
    ctl_off = so + ns + nav_bytes
    require(go == hb and ro == go + ng*gs and so == ro + nr*rs, 'invalid or overlapping sections')
    if flags & FLAG_V12_CTL:
        require(ctl_off + CTL_HEADER.size <= total, 'truncated CTL1 header')
    else:
        require(total == ctl_off, 'invalid or overlapping sections')

    def string(offset):
        require(offset < ns, 'string offset out of range')
        require(offset == 0 or data[so+offset-1] == 0, 'string offset is not a string boundary')
        end = data.find(b'\0', so+offset, min(so+ns, so+offset+MAX_TEXT+1))
        require(end >= 0, 'unterminated or overlong string')
        return data[so+offset:end].decode('utf-8', errors='strict')

    games, releases, seen_ids, seen_hashes = [], [], set(), set()
    for i in range(nr):
        r = RELEASE.unpack_from(data, ro+i*rs)
        digest, path, size, fmt, model, recipe, recipe_len, preset, dep, compat, volume, label, reserved = r
        require(reserved == bytes(8) and not any((recipe, recipe_len, preset, dep, compat, volume)),
                'unsupported release features')
        require(fmt in FORMATS.values() and model in MODELS.values() and size > 0, 'invalid media fields')
        require(digest not in seen_hashes, 'duplicate release identity')
        seen_hashes.add(digest)
        releases.append({'sha256': digest.hex(), 'path': relative_path(string(path)),
                         'bytes': size, 'formatId': fmt, 'modelId': model, 'label': string(label)})
    next_release = 0
    for i in range(ng):
        g = GAME.unpack_from(data, go+i*gs)
        identity, title, sort, detail, first, count, gf, ao, al, default, reserved16, collections, dl, reserved = g
        require(identity not in seen_ids, 'duplicate game identity')
        seen_ids.add(identity)
        require(gf == reserved16 == 0 and reserved == bytes(8), 'unknown game flags/reserved fields')
        require(first == next_release and count > 0 and first+count <= nr and default < count,
                'invalid release ownership/default')
        next_release += count
        details = string(detail)
        require(len(details.encode('utf-8')) == dl, 'detail length mismatch')
        valid_art = (ao == al == 0) or (
            ao >= ART_HEADER.size + 768 and al in (TILE_V10_BYTES, TILE_V11_BYTES)
            and (ao - ART_HEADER.size - 768) % al == 0
        )
        require(valid_art, 'invalid artwork reference')
        require(text(string(title), 'title', 255), 'empty title')
        games.append({'id': str(uuid.UUID(bytes=identity)), 'title': string(title),
                      'sort': string(sort), 'details': details, 'firstRelease': first,
                      'releaseCount': count, 'defaultRelease': default,
                      'collectionMask': collections, 'artOffset': ao, 'artLength': al})
    require(next_release == nr, 'orphan releases')

    out = {'version': [major, minor], 'generation': generation, 'games': games, 'releases': releases}
    if flags & FLAG_V11_NAV:
        nav = NAV_HEADER.unpack_from(data, so + ns)
        require(nav[0] == b'NAV1' and nav[-1] == bytes(8), 'invalid NAV1 header/reserved')
        az_jump = list(nav[1:28])
        for jmp in az_jump:
            require(jmp == INVALID_U32 or jmp < ng, 'azJump out of bounds')
        col_map = {}
        for bit, off in enumerate(nav[28:60]):
            if off != INVALID_U32:
                col_map[bit] = string(off)
        out['azJump'] = az_jump
        out['collections'] = col_map
    if flags & FLAG_V12_CTL:
        cmagic, ccount, cstride, cver, cres = CTL_HEADER.unpack_from(data, ctl_off)
        require(cmagic == b'CTL1' and cver == 1 and cres == 0 and cstride >= CTL_ENTRY_BYTES and ccount <= ng,
                'invalid CTL1 header')
        require(total == ctl_off + CTL_HEADER.size + ccount * cstride, 'CTL1 length mismatch')
        ctl_list = []
        prev_idx = -1
        for ci in range(ccount):
            eoff = ctl_off + CTL_HEADER.size + ci * cstride
            entry = _unpack_ctl_entry(data[eoff:eoff + CTL_ENTRY_BYTES], ng)
            require(entry['gameIndex'] > prev_idx, 'CTL1 entries not sorted')
            prev_idx = entry['gameIndex']
            ctl_list.append(entry)
        out['controls'] = ctl_list
    return out


def encode_artwork(palette, tiles):
    require(len(palette) == 768 and all(len(t) == 8320 for t in tiles), 'invalid artwork dimensions')
    payload = palette + b''.join(TILE.pack(b'TILE', 80, 104, 80, 0, CRC(t)) + t for t in tiles)
    fields = [b'SDEKART1', 1, 0, 80, 104, 80, 256, 1, len(tiles),
              ART_HEADER.size+len(payload), CRC(payload), 0]
    fields[-1] = CRC(ART_HEADER.pack(*fields))
    return ART_HEADER.pack(*fields) + payload


def encode_artwork_v11(ui_palette_768, tiles_v11):
    """Encode SDEKART1 v1.1 container with per-cover 672 B RGB888 palettes (32..255) & aspect fit."""
    require(len(ui_palette_768) == 768, 'invalid base UI palette length')
    blocks = []
    for tw, th, pal672, pix in tiles_v11:
        require(1 <= tw <= 80 and 1 <= th <= 104, 'invalid tile aspect dimensions')
        require(len(pal672) == 672 and len(pix) == tw * th, 'invalid per-cover palette or pixels')
        require(all(32 <= b <= 255 for b in pix), 'cover pixel uses reserved UI index (<32)')
        body = pal672 + pix + bytes(8320 - len(pix))
        blocks.append(TILE.pack(b'TILE', tw, th, tw, 1, CRC(body)) + body)
    payload = ui_palette_768 + b''.join(blocks)
    fields = [b'SDEKART1', 1, 1, 80, 104, 80, 256, 2, len(tiles_v11),
              ART_HEADER.size + len(payload), CRC(payload), 0]
    fields[-1] = CRC(ART_HEADER.pack(*fields))
    return ART_HEADER.pack(*fields) + payload


def decode_artwork(data, catalog):
    require(ART_HEADER.size <= len(data) <= MAX_BYTES, 'invalid artwork length')
    magic, major, minor, w, h, stride, colors, pv, count, total, pc, hc = ART_HEADER.unpack_from(data)
    require((magic, major, w, h, stride, colors) == (b'SDEKART1', 1, 80, 104, 80, 256), 'unsupported artwork')
    require((minor == 0 and pv == 1) or (minor == 1 and pv == 2), 'unsupported artwork version')
    tile_stride = TILE_V11_BYTES if minor == 1 else TILE_V10_BYTES
    header = bytearray(data[:ART_HEADER.size])
    struct.pack_into('<I', header, 36, 0)
    require(total == len(data) == ART_HEADER.size + 768 + count * tile_stride, 'artwork bounds mismatch')
    require(CRC(header) == hc and CRC(data[ART_HEADER.size:]) == pc, 'artwork CRC mismatch')
    tile_meta = []
    for i in range(count):
        offset = ART_HEADER.size + 768 + i * tile_stride
        tag, tw, th, ts, flags, crc = TILE.unpack_from(data, offset)
        if minor == 0:
            require((tag, tw, th, ts, flags) == (b'TILE', 80, 104, 80, 0), 'invalid tile header')
            require(CRC(data[offset + TILE.size:offset + TILE_V10_BYTES]) == crc, 'tile CRC mismatch')
        else:
            require(tag == b'TILE' and 1 <= tw <= 80 and 1 <= th <= 104 and ts == tw and flags == 1,
                    'invalid v1.1 tile header')
            body = data[offset + TILE.size:offset + TILE_V11_BYTES]
            require(CRC(body) == crc, 'tile CRC mismatch')
            pix_start = offset + TILE.size + 672
            pix_end = pix_start + tw * th
            require(all(b >= 32 for b in data[pix_start:pix_end]), 'reserved UI palette index in cover')
            require(all(b == 0 for b in data[pix_end:offset + TILE_V11_BYTES]), 'nonzero tile padding')
        tile_meta.append({'offset': offset, 'width': tw, 'height': th})
    for game in catalog['games']:
        if game['artLength']:
            require(game['artLength'] == tile_stride and game['artOffset'] + game['artLength'] <= total,
                    'missing cover tile')
    return {
        'version': [major, minor],
        'tiles': count,
        'paletteVersion': pv,
        'tileStride': tile_stride,
        'tileMeta': tile_meta,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    build = sub.add_parser('compile')
    build.add_argument('manifest', type=Path)
    build.add_argument('--assets-root', required=True, type=Path)
    build.add_argument('--output', required=True, type=Path)
    build.add_argument('--artwork', type=Path)
    build.add_argument('--allow-fixtures', action='store_true')
    build.add_argument('--minor', type=int, choices=(0, 1, 2), default=None)
    build.add_argument('--controls-db', default=None,
                       help="Optional path to controls DB dir/file or 'auto' for assets/controls")
    inspect = sub.add_parser('inspect')
    inspect.add_argument('index', type=Path)
    inspect.add_argument('--artwork', type=Path)
    args = parser.parse_args()
    if args.command == 'compile':
        minor = args.minor if args.minor is not None else (2 if args.controls_db else 1)
        data = compile_catalog(json.loads(args.manifest.read_text()), args.assets_root, args.allow_fixtures,
                               args.artwork.read_bytes() if args.artwork else None,
                               minor=minor, controls_db=args.controls_db)
        decode_catalog(data)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(data)
        print(json.dumps({'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}))
    else:
        catalog = decode_catalog(args.index.read_bytes())
        if args.artwork:
            catalog['artwork'] = decode_artwork(args.artwork.read_bytes(), catalog)
        print(json.dumps(catalog, indent=2, ensure_ascii=False))


if __name__ == '__main__':
    main()
