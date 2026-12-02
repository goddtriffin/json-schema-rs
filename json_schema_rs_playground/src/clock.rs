//! A monotonic clock for the report's timings. `std::time::Instant` panics on
//! `wasm32-unknown-unknown`, so the worker reads the browser's `performance.now()` instead.

#[cfg(all(feature = "wasm", target_arch = "wasm32"))]
mod imp {
    use js_sys::{Function, Reflect};
    use wasm_bindgen::{JsCast, JsValue};

    /// `performance.now()` in the worker's global scope, through `js-sys` rather than a
    /// `#[wasm_bindgen] extern` block: that macro emits `#[allow]`, which the workspace forbids.
    /// Not a number (never in a browser that runs the worker) when it is missing.
    fn performance_now() -> f64 {
        let performance: JsValue =
            Reflect::get(&js_sys::global(), &JsValue::from_str("performance"))
                .unwrap_or(JsValue::UNDEFINED);
        let now: Option<Function> = Reflect::get(&performance, &JsValue::from_str("now"))
            .ok()
            .and_then(|value: JsValue| value.dyn_into::<Function>().ok());
        now.and_then(|now: Function| now.call0(&performance).ok())
            .and_then(|value: JsValue| value.as_f64())
            .unwrap_or(f64::NAN)
    }

    #[derive(Debug, Clone, Copy)]
    pub struct Instant(f64);

    impl Instant {
        pub fn now() -> Self {
            Self(performance_now())
        }

        pub fn elapsed_ms(self) -> f64 {
            performance_now() - self.0
        }
    }
}

#[cfg(not(all(feature = "wasm", target_arch = "wasm32")))]
mod imp {
    #[derive(Debug, Clone, Copy)]
    pub struct Instant(std::time::Instant);

    impl Instant {
        pub fn now() -> Self {
            Self(std::time::Instant::now())
        }

        pub fn elapsed_ms(self) -> f64 {
            self.0.elapsed().as_secs_f64() * 1000.0
        }
    }
}

pub use imp::Instant;
