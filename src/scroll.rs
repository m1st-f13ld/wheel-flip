//! Как отличить колесо мыши от тачпада и как перевернуть прокрутку.

use crate::ffi::*;

/// Какие оси прокрутки колеса мыши переворачивать.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axes {
    pub vertical: bool,
    pub horizontal: bool,
}

impl Axes {
    pub const BOTH: Axes = Axes {
        vertical: true,
        horizontal: true,
    };

    pub fn describe(self) -> &'static str {
        match (self.vertical, self.horizontal) {
            (true, true) => "вертикаль и горизонталь",
            (true, false) => "только вертикаль",
            (false, true) => "только горизонталь",
            (false, false) => "ничего",
        }
    }
}

/// Откуда пришло событие прокрутки.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Колесо мыши: пошаговая прокрутка «по строкам».
    MouseWheel,
    /// Тачпад или Magic Mouse: плавная прокрутка «по пикселям»,
    /// с фазами жеста и инерцией.
    Continuous,
}

/// Определяет источник события прокрутки.
///
/// macOS сама помечает плавную (пиксельную) прокрутку в поле
/// `kCGScrollWheelEventIsContinuous`; у колеса мыши там 0.
///
/// # Safety
/// `event` — действительное событие прокрутки.
pub unsafe fn source(event: CGEventRef) -> Source {
    match unsafe { CGEventGetIntegerValueField(event, kCGScrollWheelEventIsContinuous) } {
        0 => Source::MouseWheel,
        _ => Source::Continuous,
    }
}

/// Номера полей события, в которых записан сдвиг по одной оси.
#[derive(Clone, Copy)]
struct AxisFields {
    /// Целое число строк.
    lines: CGEventField,
    /// Число строк с учётом ускорения, дробное (фиксированная точка 16.16).
    fixed: CGEventField,
    /// Сдвиг в пикселях.
    points: CGEventField,
    /// Новые поля macOS: ускоренный и «сырой» сдвиг. Только для диагностики.
    accelerated: CGEventField,
    raw: CGEventField,
}

const VERTICAL: AxisFields = AxisFields {
    lines: kCGScrollWheelEventDeltaAxis1,
    fixed: kCGScrollWheelEventFixedPtDeltaAxis1,
    points: kCGScrollWheelEventPointDeltaAxis1,
    accelerated: kCGScrollWheelEventAcceleratedDeltaAxis1,
    raw: kCGScrollWheelEventRawDeltaAxis1,
};

const HORIZONTAL: AxisFields = AxisFields {
    lines: kCGScrollWheelEventDeltaAxis2,
    fixed: kCGScrollWheelEventFixedPtDeltaAxis2,
    points: kCGScrollWheelEventPointDeltaAxis2,
    accelerated: kCGScrollWheelEventAcceleratedDeltaAxis2,
    raw: kCGScrollWheelEventRawDeltaAxis2,
};

/// Сдвиг по одной оси в трёх видах, которые читают приложения.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisDelta {
    pub lines: i64,
    pub fixed: f64,
    pub points: i64,
}

impl AxisDelta {
    unsafe fn read(event: CGEventRef, fields: AxisFields) -> Self {
        unsafe {
            Self {
                lines: CGEventGetIntegerValueField(event, fields.lines),
                fixed: CGEventGetDoubleValueField(event, fields.fixed),
                points: CGEventGetIntegerValueField(event, fields.points),
            }
        }
    }

    pub fn is_zero(&self) -> bool {
        self.lines == 0 && self.fixed == 0.0 && self.points == 0
    }
}

/// Переворачивает направление прокрутки в событии по выбранным осям.
///
/// Сдвиг по каждой оси записан в событии трижды, и разные приложения читают
/// разные поля: целое число строк, дробное число строк с учётом ускорения и
/// пиксели. Меняем знак у всех трёх.
///
/// Порядок записи важен: запись целого числа строк заставляет CoreGraphics
/// пересчитать два других поля из него заново, и ускорение прокрутки
/// теряется. Поэтому сначала читаем всё, потом пишем целое число строк и
/// только после этого — точные значения. Оси друг на друга не влияют.
///
/// # Safety
/// `event` — действительное событие прокрутки, которое можно изменять.
pub unsafe fn invert(event: CGEventRef, axes: Axes) {
    for (enabled, fields) in [(axes.vertical, VERTICAL), (axes.horizontal, HORIZONTAL)] {
        if !enabled {
            continue;
        }
        unsafe {
            let delta = AxisDelta::read(event, fields);
            CGEventSetIntegerValueField(event, fields.lines, -delta.lines);
            CGEventSetDoubleValueField(event, fields.fixed, -delta.fixed);
            CGEventSetIntegerValueField(event, fields.points, -delta.points);
        }
    }
}

/// Сдвиг по оси вместе с диагностическими полями (для `wheelflip monitor`).
#[derive(Clone, Copy, Debug)]
pub struct AxisReport {
    pub delta: AxisDelta,
    pub accelerated: f64,
    pub raw: f64,
}

impl AxisReport {
    unsafe fn read(event: CGEventRef, fields: AxisFields) -> Self {
        unsafe {
            Self {
                delta: AxisDelta::read(event, fields),
                accelerated: CGEventGetDoubleValueField(event, fields.accelerated),
                raw: CGEventGetDoubleValueField(event, fields.raw),
            }
        }
    }

    pub fn is_zero(&self) -> bool {
        self.delta.is_zero() && self.accelerated == 0.0 && self.raw == 0.0
    }
}

/// Всё интересное о событии прокрутки — для диагностики.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub source: Source,
    pub vertical: AxisReport,
    pub horizontal: AxisReport,
    /// Фаза жеста на тачпаде (начало, продолжение, конец); у колеса 0.
    pub scroll_phase: i64,
    /// Фаза инерции после того, как пальцы отпустили тачпад; у колеса 0.
    pub momentum_phase: i64,
    /// Процесс, создавший событие; у событий от устройств обычно 0.
    pub sender_pid: i64,
}

impl Snapshot {
    /// # Safety
    /// `event` — действительное событие прокрутки.
    pub unsafe fn read(event: CGEventRef) -> Self {
        unsafe {
            Self {
                source: source(event),
                vertical: AxisReport::read(event, VERTICAL),
                horizontal: AxisReport::read(event, HORIZONTAL),
                scroll_phase: CGEventGetIntegerValueField(event, kCGScrollWheelEventScrollPhase),
                momentum_phase: CGEventGetIntegerValueField(
                    event,
                    kCGScrollWheelEventMomentumPhase,
                ),
                sender_pid: CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    /// Событие прокрутки, созданное «с нуля», как его создала бы программа.
    struct TestEvent(CGEventRef);

    impl TestEvent {
        /// Пошаговая прокрутка, как от колеса мыши.
        fn wheel(vertical: i32, horizontal: i32) -> Self {
            Self::new(kCGScrollEventUnitLine, vertical, horizontal)
        }

        /// Плавная прокрутка, как от тачпада.
        fn smooth(vertical: i32, horizontal: i32) -> Self {
            Self::new(kCGScrollEventUnitPixel, vertical, horizontal)
        }

        fn new(unit: CGScrollEventUnit, vertical: i32, horizontal: i32) -> Self {
            let event = unsafe {
                CGEventCreateScrollWheelEvent2(ptr::null_mut(), unit, 2, vertical, horizontal, 0)
            };
            assert!(!event.is_null(), "CoreGraphics не создала событие");
            Self(event)
        }

        fn axis(&self, fields: AxisFields) -> AxisDelta {
            unsafe { AxisDelta::read(self.0, fields) }
        }

        /// Имитирует ускорение macOS: точные значения не кратны целым строкам.
        fn accelerate(&self, fields: AxisFields, fixed: f64, points: i64) {
            unsafe {
                CGEventSetDoubleValueField(self.0, fields.fixed, fixed);
                CGEventSetIntegerValueField(self.0, fields.points, points);
            }
        }

        fn invert(&self, axes: Axes) {
            unsafe { invert(self.0, axes) }
        }
    }

    impl Drop for TestEvent {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0.cast_const()) }
        }
    }

    fn negated(d: AxisDelta) -> AxisDelta {
        AxisDelta {
            lines: -d.lines,
            fixed: -d.fixed,
            points: -d.points,
        }
    }

    #[test]
    fn wheel_events_are_recognized_as_mouse() {
        let event = TestEvent::wheel(-3, 0);
        assert_eq!(unsafe { source(event.0) }, Source::MouseWheel);
    }

    #[test]
    fn smooth_events_are_recognized_as_trackpad() {
        let event = TestEvent::smooth(-12, 4);
        assert_eq!(unsafe { source(event.0) }, Source::Continuous);
    }

    #[test]
    fn invert_negates_every_field_of_both_axes() {
        let event = TestEvent::wheel(-3, 2);
        let (v, h) = (event.axis(VERTICAL), event.axis(HORIZONTAL));
        assert!(!v.is_zero() && !h.is_zero());

        event.invert(Axes::BOTH);

        assert_eq!(event.axis(VERTICAL), negated(v));
        assert_eq!(event.axis(HORIZONTAL), negated(h));
    }

    #[test]
    fn invert_keeps_acceleration() {
        // Если бы целое число строк писалось последним, CoreGraphics
        // пересчитала бы точные значения из него (−3 → 3.0 и 30 пикселей).
        let event = TestEvent::wheel(-3, 1);
        event.accelerate(VERTICAL, -2.75, -37);
        event.accelerate(HORIZONTAL, 1.5, 19);

        event.invert(Axes::BOTH);

        assert_eq!(
            event.axis(VERTICAL),
            AxisDelta {
                lines: 3,
                fixed: 2.75,
                points: 37
            }
        );
        assert_eq!(
            event.axis(HORIZONTAL),
            AxisDelta {
                lines: -1,
                fixed: -1.5,
                points: -19
            }
        );
    }

    #[test]
    fn invert_touches_only_selected_axes() {
        let event = TestEvent::wheel(-3, 2);
        let (v, h) = (event.axis(VERTICAL), event.axis(HORIZONTAL));

        event.invert(Axes {
            vertical: true,
            horizontal: false,
        });

        assert_eq!(event.axis(VERTICAL), negated(v));
        assert_eq!(event.axis(HORIZONTAL), h);
    }

    #[test]
    fn double_invert_restores_event() {
        let event = TestEvent::wheel(5, -1);
        event.accelerate(VERTICAL, 6.25, 71);
        let (v, h) = (event.axis(VERTICAL), event.axis(HORIZONTAL));

        event.invert(Axes::BOTH);
        event.invert(Axes::BOTH);

        assert_eq!(event.axis(VERTICAL), v);
        assert_eq!(event.axis(HORIZONTAL), h);
    }

    #[test]
    fn snapshot_reads_wheel_event() {
        let event = TestEvent::wheel(-2, 0);
        let snapshot = unsafe { Snapshot::read(event.0) };
        assert_eq!(snapshot.source, Source::MouseWheel);
        assert_eq!(snapshot.vertical.delta.lines, -2);
        assert!(snapshot.horizontal.is_zero());
        assert_eq!((snapshot.scroll_phase, snapshot.momentum_phase), (0, 0));
    }
}
