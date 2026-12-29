use super::*;

#[test]
fn test_to_unpadded_be_bytes() {
    assert_eq!(100u128.to_unpadded_be_bytes(), vec![100]);
    assert_eq!(256u128.to_unpadded_be_bytes(), vec![1, 0]);
    assert_eq!(255u128.to_unpadded_be_bytes(), vec![255]);
    assert_eq!(65535u128.to_unpadded_be_bytes(), vec![255, 255]);
    assert_eq!(16_909_060_u128.to_unpadded_be_bytes(), vec![1, 2, 3, 4]);
    assert_eq!(0u128.to_unpadded_be_bytes(), vec![0]);
    assert_eq!(
        18_446_744_073_709_551_615_u128.to_unpadded_be_bytes(),
        vec![255, 255, 255, 255, 255, 255, 255, 255]
    );
    assert_eq!(
        340_282_366_920_938_463_463_374_607_431_768_211_455_u128.to_unpadded_be_bytes(),
        vec![
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255
        ]
    );
}

#[test]
fn test_to_unpadded_le_bytes() {
    assert_eq!(100u128.to_unpadded_le_bytes(), vec![100]);
    assert_eq!(256u128.to_unpadded_le_bytes(), vec![0, 1]);
    assert_eq!(255u128.to_unpadded_le_bytes(), vec![255]);
    assert_eq!(65535u128.to_unpadded_le_bytes(), vec![255, 255]);
    assert_eq!(16_909_060_u128.to_unpadded_le_bytes(), vec![4, 3, 2, 1]);
    assert_eq!(0u128.to_unpadded_le_bytes(), vec![0]);
    assert_eq!(
        18_446_744_073_709_551_615_u128.to_unpadded_le_bytes(),
        vec![255, 255, 255, 255, 255, 255, 255, 255]
    );
    assert_eq!(
        340_282_366_920_938_463_463_374_607_431_768_211_455_u128.to_unpadded_le_bytes(),
        vec![
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255
        ]
    );
}

#[test]
fn test_from_padded_be_bytes() {
    assert_eq!(u128::from_unpadded_be_bytes(&[100]).unwrap(), 100);
    assert_eq!(u128::from_unpadded_be_bytes(&[1, 0]).unwrap(), 256);
    assert_eq!(u128::from_unpadded_be_bytes(&[255]).unwrap(), 255);
    assert_eq!(u128::from_unpadded_be_bytes(&[0, 0, 1, 0]).unwrap(), 256);
    assert_eq!(u128::from_unpadded_be_bytes(&[255, 255]).unwrap(), 65535);
    assert_eq!(
        u128::from_unpadded_be_bytes(&[1, 2, 3, 4]).unwrap(),
        16_909_060
    );
    assert_eq!(u128::from_unpadded_be_bytes(&[]).unwrap(), 0);
    assert_eq!(u128::from_unpadded_be_bytes(&[0]).unwrap(), 0);
    assert_eq!(
        u128::from_unpadded_be_bytes(&[255, 255, 255, 255, 255, 255, 255, 255]).unwrap(),
        18_446_744_073_709_551_615
    );
    assert_eq!(
        u128::from_unpadded_be_bytes(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100]).unwrap(),
        100
    );
    assert!(u128::from_unpadded_be_bytes(&[1; 17]).is_err());
}

#[test]
fn test_from_padded_le_bytes() {
    assert_eq!(u128::from_unpadded_le_bytes(&[100]).unwrap(), 100);
    assert_eq!(u128::from_unpadded_le_bytes(&[1, 0]).unwrap(), 1);
    assert_eq!(u128::from_unpadded_le_bytes(&[0, 1]).unwrap(), 256);
    assert_eq!(u128::from_unpadded_le_bytes(&[255]).unwrap(), 255);
    assert_eq!(u128::from_unpadded_le_bytes(&[0, 1, 0, 0]).unwrap(), 256);
    assert_eq!(u128::from_unpadded_le_bytes(&[255, 255]).unwrap(), 65535);
    assert_eq!(
        u128::from_unpadded_le_bytes(&[4, 3, 2, 1]).unwrap(),
        16_909_060
    );
    assert_eq!(u128::from_unpadded_le_bytes(&[]).unwrap(), 0);
    assert_eq!(u128::from_unpadded_le_bytes(&[0]).unwrap(), 0);
    assert_eq!(
        u128::from_unpadded_le_bytes(&[255, 255, 255, 255, 255, 255, 255, 255]).unwrap(),
        18_446_744_073_709_551_615
    );
    assert_eq!(
        u128::from_unpadded_le_bytes(&[100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
        100
    );
    assert!(u128::from_unpadded_le_bytes(&[1; 17]).is_err());
}
