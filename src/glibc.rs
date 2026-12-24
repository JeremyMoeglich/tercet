//! Keep Tercet running on glibc 2.34, which Enterprise Linux 9 has. These two
//! are all it calls that a newer build system ties to 2.35. Defining them here
//! means the linker never asks glibc.

#[unsafe(no_mangle)]
extern "C" fn hypot(x: f64, y: f64) -> f64 {
    libm::hypot(x, y)
}

#[unsafe(no_mangle)]
extern "C" fn hypotf(x: f32, y: f32) -> f32 {
    libm::hypotf(x, y)
}
