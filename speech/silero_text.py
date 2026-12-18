"""Expand Russian numerals and resolve stress before synthesis."""

import re
from datetime import date
from functools import cache, lru_cache

from num2words import num2words
from pymorphy3 import MorphAnalyzer


VOWELS = "аеёиоуыэюя"
LETTER = "[а-яё]"
MARKED_WORD = re.compile(rf"(?:\+?[{VOWELS}]|{LETTER})+", re.IGNORECASE)
ACUTE = re.compile(rf"([{VOWELS}])\u0301", re.IGNORECASE)
NUMBER = re.compile(
    r"""
    (?<![0-9.])(?P<dotted>[0-9]+(?:\.[0-9]+){2,})
    | (?<!\w)(?P<clock>[0-9]{1,2}:[0-9]{2})(?![\w:])
    | (?P<sign>(?<![\w)])[+−-])?
      (?P<whole>[0-9]{1,3}(?:[ \u00a0\u202f][0-9]{3})+(?![0-9])|[0-9]+)
      (?:[.,](?P<fraction>[0-9]+))?
      (?:(?P<percent>[ \t\u00a0\u202f]*%)|-(?P<ending>й|я|е|го|му|м|ой|ую|ые|х|ми)(?!\w))?
    """,
    re.VERBOSE | re.IGNORECASE,
)
PREPOSITION = re.compile(rf"({LETTER}+)\s+$", re.IGNORECASE)
FOLLOWING_WORDS = re.compile(rf"\s+({LETTER}+)(?:\s+({LETTER}+))?(?:\s+({LETTER}+))?", re.IGNORECASE)
PREPOSITION_CASES = {
    **dict.fromkeys("без близ более возле вместо внутри вокруг до для из около от после против свыше у".split(), "gent"),
    **dict.fromkeys(("к", "ко", "согласно"), "datv"),
    **dict.fromkeys(("между", "над", "перед"), "ablt"),
    **dict.fromkeys(("о", "об", "обо", "при"), "loct"),
}
CASES = {"nomn": "n", "gent": "g", "datv": "d", "accs": "a", "ablt": "i", "loct": "p"}
GENDERS = {"masc": "m", "femn": "f", "neut": "n"}
MONTHS = (
    "января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа",
    "сентября", "октября", "ноября", "декабря",
)
SHARED_MONTH = re.compile(r"\s+(?:и|или|по)\s+[0-9]{1,2}\s+(" + "|".join(MONTHS) + r")\b",
                          re.IGNORECASE)
YEAR_CASES = {"год": "nomn", "года": "gent", "году": "loct", "годом": "ablt", "годе": "loct"}
ORDINAL_ENDINGS = {
    "й": ("masc", "nomn"), "я": ("femn", "nomn"), "е": ("neut", "nomn"),
    "го": ("masc", "gent"), "му": ("masc", "datv"), "м": ("masc", "loct"),
    "ой": ("femn", "gent"), "ую": ("femn", "accs"), "ые": ("masc", "nomn"),
    "х": ("masc", "gent"), "ми": ("masc", "ablt"),
}
PLURAL_ENDINGS = {"ые", "х", "ми"}
STRESS_OVERRIDES = {
    "звонит": "звон+ит", "позвонит": "позвон+ит", "каталог": "катал+ог",
    "договор": "догов+ор", "торты": "т+орты", "красивее": "крас+ивее",
    "жалюзи": "жалюз+и", "квартал": "кварт+ал", "обеспечение": "обесп+ечение",
}
HOMOGRAPHS = re.compile(r"(?<![а-яё+])(?:замок|замк(?:а|у|ом|е|и|ов|ам|ами|ах)|атлас(?:а|у|ом|е|ы|ов|ам|ами|ах)?)(?![а-яё+])",
                       re.IGNORECASE)
CLAUSE_BOUNDARY = re.compile(r"[,.;:!?…—]")
# Local syntactic cues take priority over other nouns in the same clause.
INSIDE_CASTLE = re.compile(
    r"\b(?:вход|ворота|дорог[ау]|путь|экскурси[яю]|путешествие)\s+(?:в|к)\s+(?:[а-яё]+\s+){0,2}$",
    re.IGNORECASE,
)
LOCK_PURPOSE = re.compile(
    r"^\s*,?\s*(?:чтобы|для того чтобы)\s+(?:починить|запереть|закрыть|защитить)\s+"
    r"(?:[а-яё]+\s+){0,2}(?:вход|дверь|калитку|ворота)\b", re.IGNORECASE,
)
LOCK_CONTEXT = re.compile(r"\b(?:двер[а-яё]*|навесн[а-яё]*|врезн[а-яё]*|запер[а-яё]*|запира[а-яё]*)\b", re.IGNORECASE)
CASTLE_CONTEXT = re.compile(r"\b(?:на холме|средневеков[а-яё]*|крепост[а-яё]*|двор(?:ец|ца|цу)|башн[а-яё]*)\b", re.IGNORECASE)
MAP_CONTEXT = re.compile(r"\b(?:школьник[а-яё]*|географ[а-яё]*|картограф[а-яё]*|карт(?:а|ы|е|у|ой|ами|ах))\b", re.IGNORECASE)
FABRIC_CONTEXT = re.compile(r"\b(?:портн[а-яё]*|ткан[а-яё]*|плать[а-яё]*|ш[её]лк[а-яё]*|подкладк[а-яё]*)\b", re.IGNORECASE)


# Keep the model's reading unless the local context is unambiguous. Match
# immediate neighbours so two uses of the same word can differ in one clause.
SILERO_CUES = {
    "плачу": (
        (r"^плачу (?:за|по счёту|по счету|картой|наличными|налоги|аренду|кредит)\b", "плач+у"),
        (r"^плачу (?:навзрыд|от (?:радости|счастья|горя|боли|обиды))\b", "пл+ачу"),
    ),
    "горе": ((r"^на горе (?:сто[яи]|возвыша|раст|леж|был|располож)", "гор+е"),),
    "замок": ((r"^(?:старинный|рыцарский|королевский|средневековый) замок\b", "з+амок"),),
    "замки": ((r"^(?:висели|навесные|дверные|тяжёлые|тяжелые) замки\b", "замк+и"),),
    "мука": (
        (r"^(?:пшеничная|ржаная|цельнозерновая|кукурузная) мука\b", "мук+а"),
        (r"^(?:сплошная|сущая|настоящая|невыносимая) мука\b", "м+ука"),
    ),
    "белки": (
        (r"^белки (?:и жиры|нужны мышцам|расщепляются|состоят из аминокислот)\b", "белк+и"),
        (r"^белки (?:прыгают|грызут|запасают|скачут)\b", "б+елки"),
    ),
    "уже": ((r"^(?:стала|стало|стали|стал) уже(?:[.!?,…]|$)", "+уже"),),
}


@cache
def morphology():
    return MorphAnalyzer()


@lru_cache(maxsize=2048)
def parses(word):
    return tuple(parse for parse in morphology().parse(word) if parse.is_known)


def following_nouns(words):
    for word in words:
        analyses = parses(word)
        if not analyses:
            break
        if analyses[0].tag.POS != "ADJF":
            return [item.tag for item in analyses if item.tag.POS == "NOUN"]
    return []


def number_case(preposition, nouns):
    if preposition in PREPOSITION_CASES:
        return PREPOSITION_CASES[preposition]
    forms = {noun.case for noun in nouns}
    if preposition in {"с", "со"}:
        return "ablt" if "ablt" in forms else "gent"
    if preposition == "по" and "datv" in forms:
        return "datv"
    if preposition in {"в", "во", "на"} and forms.intersection(("loct", "loc2")):
        return "loct"
    if forms and forms <= {"gent", "accs"} and "accs" in forms:
        return "accs"
    for case in ("datv", "ablt", "loct"):
        if case in forms and not forms.intersection(("nomn", "gent", "accs")):
            return case
    return "nomn"


def words_for(value, case="nomn", gender="masc", *, ordinal=False, plural=False, animate=False):
    return num2words(
        value, lang="ru", to="ordinal" if ordinal else "cardinal",
        case=CASES[case], gender=GENDERS.get(gender, "m"), plural=plural, animate=animate,
    )


def digits_for(digits):
    return " ".join(num2words(int(digit), lang="ru") for digit in digits)


def counted_form(value, case):
    one = value % 10 == 1 and value % 100 != 11
    few = 2 <= value % 10 <= 4 and not 12 <= value % 100 <= 14
    if one:
        return case, "sing"
    if case in {"nomn", "accs"}:
        return "gent", "sing" if few else "plur"
    return case, "plur"


def counted_unit(lemma, value, case):
    inflection = parses(lemma)[0].inflect(set(counted_form(value, case)))
    return inflection.word


def decimal_words(whole, fraction, case):
    if len(fraction) > 6:
        return f"{words_for(whole, case)} запятая {digits_for(fraction)}"
    value = int(fraction)
    one = whole % 10 == 1 and whole % 100 != 11
    adjective_case = "gent" if not one and case in {"nomn", "accs"} else case
    whole_form = parses("целый")[0].inflect({adjective_case, "sing", "femn"} if one
                                            else {adjective_case, "plur"}).word
    fraction_one = value % 10 == 1 and value % 100 != 11
    fraction_case = "gent" if not fraction_one and case in {"nomn", "accs"} else case
    denominator = words_for(10 ** len(fraction), fraction_case, "femn",
                            ordinal=True, plural=not fraction_one)
    return f"{words_for(whole, case, 'femn')} {whole_form} {words_for(value, case, 'femn')} {denominator}"


def dotted_words(text, case, following):
    parts = text.split(".")
    if len(parts) == 3 and len(parts[0]) <= 2 and len(parts[1]) <= 2 and len(parts[2]) == 4:
        day, month, year = map(int, parts)
        try:
            date(year, month, day)
        except ValueError:
            pass
        else:
            suffix = "" if following == "года" else " года"
            return (f"{words_for(day, case, 'neut', ordinal=True)} {MONTHS[month - 1]} "
                    f"{words_for(year, 'gent', ordinal=True)}{suffix}")
    return " точка ".join(
        digits_for(part) if len(part) > 12 or (len(part) > 1 and part.startswith("0"))
        else words_for(int(part))
        for part in parts
    )


def clock_words(text, case):
    hour, minute = map(int, text.split(":"))
    if hour > 23 or minute > 59:
        return f"{words_for(hour)} двоеточие {words_for(minute)}"
    result = f"{words_for(hour, case)} {counted_unit('час', hour, case)}"
    if minute:
        result += f" {words_for(minute, case, 'femn')} {counted_unit('минута', minute, case)}"
    return result


def expand_numbers(text):
    def replace(match):
        prefix = PREPOSITION.search(text[:match.start()].replace("\u0301", ""))
        preposition = prefix[1].lower() if prefix else ""
        context = FOLLOWING_WORDS.match(text[match.end():].replace("\u0301", ""))
        following = tuple(word.lower() for word in context.groups() if word) if context else ()
        unit = following[0] if following else ""
        nouns = following_nouns(following)
        case = number_case(preposition, nouns)
        if match["dotted"]:
            return dotted_words(match["dotted"], case, unit)
        if match["clock"]:
            return clock_words(match["clock"], case)

        whole = "".join(match["whole"].split())
        prefix = {"+": "плюс ", "-": "минус ", "−": "минус "}.get(match["sign"], "")
        if len(whole) > 12 or (len(whole) > 1 and whole.startswith("0") and not match["fraction"]):
            spoken = digits_for(whole)
            if match["fraction"]:
                spoken += " запятая " + digits_for(match["fraction"])
            if match["percent"]:
                spoken += " процентов"
            return f" {prefix}{spoken} "

        value = int(whole)
        if match["fraction"]:
            spoken = decimal_words(value, match["fraction"], case)
        elif match["percent"]:
            spoken = words_for(value, case)
        elif match["ending"]:
            ending = match["ending"].lower()
            gender, suffix_case = ORDINAL_ENDINGS[ending]
            if ending == "й" and nouns and nouns[0].gender:
                gender = nouns[0].gender
            if ending == "м" and preposition in {"с", "со"}:
                case = "ablt"
            spoken = words_for(value, suffix_case if case == "nomn" else case, gender,
                               ordinal=True, plural=ending in PLURAL_ENDINGS)
        elif 1 <= value <= 31 and (unit in MONTHS or SHARED_MONTH.match(text, match.end())):
            day_case = PREPOSITION_CASES.get(preposition, "gent" if preposition in {"с", "со"} else "nomn")
            spoken = words_for(value, day_case, "neut", ordinal=True)
        elif 1000 <= value <= 2999 and unit in YEAR_CASES:
            year_case = YEAR_CASES[unit] if case == "nomn" else case
            spoken = words_for(value, year_case, ordinal=True)
        else:
            noun = next((tag for tag in nouns if tag.case == case), nouns[0] if nouns else None)
            spoken = words_for(value, case, noun.gender if noun else "masc",
                               animate=noun is not None and noun.animacy == "anim")
        if match["percent"]:
            unit_form = "процента" if match["fraction"] else counted_unit("процент", value, case)
            spoken += " " + unit_form
        return f" {prefix}{spoken} "

    return NUMBER.sub(replace, text)


# DeepSeek only suggests a word. Never pass formatting or SSML from a reply
# through to the model. Rebuild the focus mark after number and stress expansion.
FOCUS_WORD = re.compile(r"(?<![\w-])‹([а-яё\u0301]+)›(?![\w-])", re.IGNORECASE)
FOCUS_CUES = (
    re.compile(r"\bне\s+[а-яё]+,\s+а\s+(?!(?:потом|затем|когда|если|это|его|она)\b)([а-яё]{3,})\b"),
    re.compile(r"\b(вдруг|внезапно|наконец|неужели|действительно|совсем|особенно|именно)\b"),
    re.compile(r"\b(?:ты|вы)\s+(?:бы\s+)?(тоже|слышишь|слышите|помнишь|помните)\b[^.!?]*\?"),
)


def silero_focus(text, source, intonation):
    """Add at most one gentle focus or stronger emphasis per passage."""
    if intonation not in ("conversational", "expressive", "natural"):
        return text
    plain = text.lower().replace("+", "")
    candidates = [word.lower().replace("\u0301", "") for word in FOCUS_WORD.findall(source)]
    if not candidates and "‹" not in source:
        # In natural speech only a clear contrast justifies automatic focus.
        # Let the model infer the question contour from the whole sentence.
        for cue in (FOCUS_CUES[:1] if intonation == "natural" else FOCUS_CUES):
            if match := cue.search(plain):
                candidates.append(match[1])
                break
    if not candidates:
        return text

    # Silero locates words by spelling. Repeated words could shift emphasis
    # to the wrong occurrence. Keep their original reading instead.
    words = list(MARKED_WORD.finditer(text))
    for candidate in candidates:
        if len(candidate) < 3 or not any(c in VOWELS for c in candidate):
            continue
        hits = [m for m in words if m[0].lower().replace("+", "") == candidate]
        if len(hits) != 1:
            continue
        hit = hits[0]
        before, after = text[:hit.start()], text[hit.end():]
        hyphens = ("-", "‐", "‑")
        if before.endswith(hyphens) or after.startswith(hyphens):
            continue
        star = "**" if intonation == "expressive" else "*"
        return before + star + hit[0] + star + after
    return text


def natural_ssml(text):
    """Use only internally generated markup. Leave unmarked speech to Silero."""
    from xml.sax.saxutils import escape

    # Keep a question intact. Slow only a short contrast or explanation,
    # never the remaining sentences in the same model call.
    parts = re.split(r'(?<=[.!?])\s+', text)
    segments = []
    changed = False
    for part in parts:
        match = re.search(r'(?:\s+[—–]\s+|:\s+|,\s+(?=а\s+\*))', part)
        if not match or "?" in part or not 1 <= len(part[match.end():].split()) <= 10:
            segments.append(escape(part))
            continue
        lead, tail = part[:match.start()], part[match.end():]
        if not lead.strip() or lead.count("*") % 2:
            segments.append(escape(part))
            continue
        # Silero uses punctuation to place the break. Removing it can turn
        # the same short SSML pause into a full stop of over a second.
        pause = "" if match[0].startswith(",") else '<break time="80ms"/>'
        segments.append(f'{escape(lead + match[0])}{pause}'
                        f'<prosody rate="96%">{escape(tail)}</prosody>')
        changed = True
    if changed:
        return "<speak>" + " ".join(segments) + "</speak>"
    return None


def silero_hints(text):
    """Correct generated accents on the speech path only. Explicit + marks win."""
    def correct(match):
        raw = match[0]
        if "+" in raw:
            return raw
        word = raw.replace("\u0301", "").lower()
        if word in STRESS_OVERRIDES:
            return STRESS_OVERRIDES[word]
        if word in SILERO_CUES:
            left = text[:match.start()].replace("\u0301", "").lower().split()
            right = text[match.end():].replace("\u0301", "").lower()
            phrase = word + right
            pair = left[-1] + " " + phrase if left else phrase
            for pattern, marked in SILERO_CUES[word]:
                if re.match(pattern, phrase) or re.match(pattern, pair):
                    return marked
        if raw.count("\u0301") > 1 or "ё" in word:
            return raw.replace("\u0301", "")
        return raw

    return re.sub(r"[а-яё+\u0301]+", correct, text, flags=re.IGNORECASE)


def preserve_stress(text):
    text = ACUTE.sub(r"+\1", text)
    text = re.sub(rf"(?<=[0-9])\+|\+(?![{VOWELS}])", " плюс ", text, flags=re.IGNORECASE)
    text = MARKED_WORD.sub(lambda match: STRESS_OVERRIDES.get(match[0].lower(), match[0]), text)

    def resolve_homograph(match):
        word = match[0].lower()
        left = CLAUSE_BOUNDARY.split(text[:match.start()])[-1]
        right = CLAUSE_BOUNDARY.split(text[match.end():], maxsplit=1)[0]
        context = left + " " + right
        if word.startswith("зам"):
            if INSIDE_CASTLE.search(left):
                return "з+" + word[1:]
            lock = bool(LOCK_CONTEXT.search(context) or LOCK_PURPOSE.search(text[match.end():])
                        or re.search(r"\b(?:на|под)\s+$", left, re.IGNORECASE)
                        and re.search(r"\b(?:закры|зап|повес|постав)[а-яё]*\b", left, re.IGNORECASE))
            castle = bool(CASTLE_CONTEXT.search(context))
            if lock and not castle:
                # замо́к, замка́, замко́в, замка́ми
                vowel = 3 if word == "замок" else 4
                return word[:vowel] + "+" + word[vowel:]
            if castle and not lock:
                return "з+" + word[1:]
        else:
            maps = bool(MAP_CONTEXT.search(context))
            fabric = bool(FABRIC_CONTEXT.search(context))
            if maps and not fabric:
                return "+" + word
            if fabric and not maps:
                return "атл+" + word[3:]
        return match[0]

    return HOMOGRAPHS.sub(resolve_homograph, text)


def acute_marks(text):
    """Convert the internal +vowel convention to combining acute accents."""
    return re.sub(rf"\+([{VOWELS}])", r"\1" + "\u0301", text, flags=re.IGNORECASE)


def accentuate(text, accent, *, monosyllables=False):
    """Use sentence context for ё and stress without overriding user-supplied marks."""
    original = list(MARKED_WORD.finditer(text))
    predicted = accent.process_all(text.replace("+", ""))
    words = list(MARKED_WORD.finditer(predicted))
    # RUAccent normally preserves all word boundaries. Never let a tokenizer
    # mismatch transfer a forced stress to a different word.
    if len(original) != len(words):
        return acute_marks(text)
    result = []
    end = 0
    for src, dst in zip(original, words):
        word = dst[0]
        if "+" in src[0]:
            word = src[0]
        elif not monosyllables and sum(c in VOWELS for c in word.lower()) <= 1:
            word = word.replace("+", "")
        result.extend((text[end:src.start()], acute_marks(word)))
        end = src.end()
    return "".join(result) + text[end:]
