mod coordinate;
mod gradient;
mod interpolation;

use core::f64::consts::PI;

pub use coordinate::{fast_floor, fast_floor_simd, fast_lfloor, wrap, wrap_simd};
pub use gradient::{GRADIENT, GRADIENT_F32, corner_noise_3d, dot, grad_dot, grad_dot_simd};
pub use interpolation::{
    clamp, clamp_i32, clamped_lerp, clamped_lerp_simd, inverse_lerp, lerp, lerp_simd, lerp2,
    lerp2_simd, lerp3, lerp3_simd, map, map_clamped, smoothstep, smoothstep_derivative,
    smoothstep_simd,
};

/// Bias a noise value towards extremes (-1 or 1) using a sine curve.
///
/// Java reference: `NoiseUtils.biasTowardsExtreme(double, double)`
#[inline]
#[must_use]
pub fn bias_towards_extreme(noise: f64, factor: f64) -> f64 {
    noise + (PI * noise).sin() * factor / PI
}

/// Cube a value.
#[inline]
#[must_use]
pub fn cube(x: f64) -> f64 {
    x * x * x
}

/// Square a value.
#[inline]
#[must_use]
pub fn square(x: f64) -> f64 {
    x * x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64, eps: f64) {
        assert!(
            (actual - expected).abs() <= eps,
            "expected {expected} (+/- {eps}), got {actual}"
        );
    }

    #[test]
    fn cube_square_and_bias_towards_extreme_match_vanilla_formulas() {
        assert_close(square(-3.5), 12.25, 1e-12);
        assert_close(cube(-2.0), -8.0, 1e-12);
        assert_close(bias_towards_extreme(0.0, 1.0), 0.0, 1e-12);
        assert_close(bias_towards_extreme(1.0, 1.0), 1.0, 1e-12);
        assert_close(bias_towards_extreme(-1.0, 1.0), -1.0, 1e-12);
        assert_close(bias_towards_extreme(0.5, 1.0), 0.5 + 1.0 / PI, 1e-12);
    }

    #[test]
    fn interpolation_and_mapping_functions_handle_boundaries() {
        assert_close(lerp(0.25_f64, 10.0, 20.0), 12.5, 1e-12);
        assert_close(clamped_lerp(10.0_f64, 20.0, -0.5), 10.0, 1e-12);
        assert_close(clamped_lerp(10.0_f64, 20.0, 1.5), 20.0, 1e-12);
        assert_close(clamped_lerp(10.0_f64, 20.0, 0.5), 15.0, 1e-12);
        assert_close(inverse_lerp(15.0, 10.0, 20.0), 0.5, 1e-12);
        assert_close(map(5.0, 0.0, 10.0, 100.0, 200.0), 150.0, 1e-12);
        assert_close(map_clamped(-5.0_f64, 0.0, 10.0, 100.0, 200.0), 100.0, 1e-12);
        assert_close(map_clamped(25.0_f64, 0.0, 10.0, 100.0, 200.0), 200.0, 1e-12);
        assert_eq!(clamp_i32(-5, 0, 10), 0);
        assert_eq!(clamp_i32(15, 0, 10), 10);
        assert_close(clamp(2.5, 0.0, 1.0), 1.0, 1e-12);
    }

    #[test]
    fn bilinear_trilinear_and_smoothstep_are_consistent() {
        assert_close(lerp2(0.5_f64, 0.5, 0.0, 2.0, 4.0, 6.0), 3.0, 1e-12);
        assert_close(
            lerp3(0.5_f64, 0.5, 0.5, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0),
            3.5,
            1e-12,
        );
        assert_close(smoothstep(0.0_f64), 0.0, 1e-12);
        assert_close(smoothstep(0.5_f64), 0.5, 1e-12);
        assert_close(smoothstep(1.0_f64), 1.0, 1e-12);
        assert_close(smoothstep_derivative(0.0_f64), 0.0, 1e-12);
        assert_close(smoothstep_derivative(0.5_f64), 1.875, 1e-12);
        assert_close(smoothstep_derivative(1.0_f64), 0.0, 1e-12);
    }

    #[test]
    fn coordinate_helpers_match_floor_semantics_for_negatives() {
        assert_eq!(fast_floor(3.9), 3);
        assert_eq!(fast_floor(-0.1), -1);
        assert_eq!(fast_floor(-3.0), -3);
        assert_eq!(fast_lfloor(-1.5), -2);
        assert_close(wrap(10.5), 10.5, 1e-12);
        assert_close(dot(&[1.0, -2.0, 3.0], 2.0, 3.0, 4.0), 8.0, 1e-12);
        assert!((grad_dot(0, 1.0, 2.0, 3.0) - 3.0).abs() <= 1e-6);
    }
}
