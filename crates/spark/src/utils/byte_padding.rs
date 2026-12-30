pub trait BytePadding: Sized {
    fn to_unpadded_be_bytes(&self) -> Vec<u8>;
    fn to_unpadded_le_bytes(&self) -> Vec<u8>;

    fn from_unpadded_be_bytes(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error>>;
    fn from_unpadded_le_bytes(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error>>;
}

impl BytePadding for u128 {
    fn to_unpadded_be_bytes(&self) -> Vec<u8> {
        if *self == 0 {
            return vec![0];
        }
        self.to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect()
    }

    fn to_unpadded_le_bytes(&self) -> Vec<u8> {
        if *self == 0 {
            return vec![0];
        }
        let mut bytes = self.to_le_bytes().to_vec();
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        bytes
    }

    fn from_unpadded_be_bytes(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        if bytes.len() > 16 {
            return Err("Input bytes exceed u128 size".into());
        }
        Ok(bytes
            .iter()
            .fold(0u128, |acc, &byte| (acc << 8) | u128::from(byte)))
    }

    fn from_unpadded_le_bytes(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        if bytes.len() > 16 {
            return Err("Input bytes exceed u128 size".into());
        }
        Ok(bytes
            .iter()
            .rev()
            .fold(0u128, |acc, &byte| (acc << 8) | u128::from(byte)))
    }
}

#[cfg(test)]
mod tests;
