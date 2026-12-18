import unittest

from engine import spoken_text


class SileroTextTests(unittest.TestCase):
    def test_numbers_agree_with_nouns_and_prepositions(self):
        examples = (
            ("Мы провели 2 встречи к 18 часам.", "Мы провели две встречи к восемнадцати часам."),
            ("1 окно и 2 новые задачи.", "одно окно и две новые задачи."),
            ("Из 2 групп, с 2 командами, в 2 городах.", "Из двух групп, с двумя командами, в двух городах."),
            ("Я помог 2 клиентам.", "Я помог двум клиентам."),
        )
        for source, expected in examples:
            with self.subTest(source=source):
                self.assertEqual(spoken_text(source, for_silero=True), expected)

    def test_numbers_in_common_written_formats(self):
        examples = (
            ("В 2026 году.", "В две тысячи двадцать шестом году."),
            ("12.05.2026 года в 09:05.",
             "двенадцатое мая две тысячи двадцать шестого года в девять часов пять минут."),
            ("На 2-й странице.", "На второй странице."),
            ("На 2 и 3 апреля.", "На второе и третье апреля."),
            ("От -1% до 2,5%.", "От минус одного процента до двух целых пяти десятых процента."),
            ("2+2=4. Код 0123.", "два плюс два равно четыре. Код ноль один два три."),
            ("Версия 1.2.3.", "Версия один точка два точка три."),
        )
        for source, expected in examples:
            with self.subTest(source=source):
                self.assertEqual(spoken_text(source, for_silero=True), expected)

    def test_stress_depends_on_context_and_respects_explicit_marks(self):
        self.assertEqual(
            spoken_text("На двери висел замок, а на холме стоял старый замок.", for_silero=True),
            "На двери висел зам+ок, а на холме стоял старый з+амок.",
        )
        self.assertEqual(
            spoken_text("Школьник открыл атлас, портной выбрал атлас для платья.", for_silero=True),
            "Школьник открыл +атлас, портной выбрал атл+ас для платья.",
        )
        self.assertEqual(
            spoken_text("На двери висел за́мок. Это зам+ок. Красивее! Открой OpenCode.", for_silero=True),
            "На двери висел з+амок. Это зам+ок. крас+ивее! Открой +оупен к+оуд.",
        )
        self.assertEqual(spoken_text("Я вижу замок.", for_silero=True), "Я вижу замок.")

    def test_silero_corrects_confident_readings_and_keeps_other_hints(self):
        for text, expected in [
            ("Я пла́чу за кофе, а потом плачу́ от счастья.", "Я плач+у за кофе, а потом пл+ачу от счастья."),
            ("Плачу картой. Я плачу от горя.", "плач+у картой. Я пл+ачу от горя."),
            ("На го́ре стоял старинный замо́к.", "На гор+е стоял старинный з+амок."),
            ("Это зво́нит отец. Из 2 гру́пп.", "Это звон+ит отец. Из двух гр+упп."),
            ("Мне до́роги эти места. Доро́ги пусты.", "Мне д+ороги эти места. Дор+оги пусты."),
            ("Тут плачу́. Вот му́ка. Пойдём!", "Тут плач+у. Вот м+ука. Пойдём!"),
            ("Я плачу. Это 2+2.", "Я плачу. Это два плюс два."),
            ("Я пла́чу́. Всё́ хорошо.", "Я плачу. Всё хорошо."),
        ]:
            with self.subTest(text=text):
                self.assertEqual(spoken_text(text, for_silero=True), expected)
        self.assertEqual(spoken_text("Я пла́чу за кофе.", for_local=True), "Я пл+ачу за кофе.")

    def test_legacy_russian_voice_keeps_its_normalizer(self):
        self.assertEqual(spoken_text("2 встречи, 1%. 2+2."), "два встречи, один процентов . два плюс два .")


if __name__ == "__main__":
    unittest.main()
