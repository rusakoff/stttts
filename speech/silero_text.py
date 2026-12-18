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
        prefix = PREPOSITION.search(text[:match.start()])
        preposition = prefix[1].lower() if prefix else ""
        context = FOLLOWING_WORDS.match(text, match.end())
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
