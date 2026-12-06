SET NAMES utf8mb4;
USE juiz_test;

CREATE TABLE digits (n INT PRIMARY KEY);
INSERT INTO digits (n) VALUES (0), (1), (2), (3), (4), (5), (6), (7), (8), (9);

CREATE TABLE type_samples (
  id INT PRIMARY KEY,
  c_tinyint TINYINT,
  c_bigint_unsigned BIGINT UNSIGNED,
  c_decimal DECIMAL(20, 6),
  c_double DOUBLE,
  c_bit BIT(8),
  c_varchar VARCHAR(50),
  c_text TEXT,
  c_blob BLOB,
  c_date DATE,
  c_datetime DATETIME(6),
  c_time TIME,
  c_year YEAR,
  c_enum ENUM('a', 'b'),
  c_set SET('x', 'y'),
  c_json JSON
) DEFAULT CHARSET = utf8mb4;

INSERT INTO type_samples VALUES (
  1, -128, 18446744073709551615, 12345678901234.123456, 1.5, b'10100101',
  'juiz', '日本語テキスト🦌', X'00FF10', '2026-11-17', '2026-11-17 12:34:56.789012',
  '-12:34:56', 2026, 'b', 'x,y', '{"key": [1, 2, 3]}'
);

INSERT INTO type_samples (id) VALUES (2);

SET SESSION sql_mode = '';
INSERT INTO type_samples (id, c_date, c_datetime) VALUES (3, '0000-00-00', '0000-00-00 00:00:00');

CREATE TABLE edit_samples (
  id INT AUTO_INCREMENT PRIMARY KEY,
  label VARCHAR(50) NOT NULL
) DEFAULT CHARSET = utf8mb4;
INSERT INTO edit_samples (label) VALUES ('one'), ('two'), ('three');

DELIMITER //
CREATE PROCEDURE two_results()
BEGIN
  SELECT 1 AS first_result;
  SELECT 'two' AS second_result, 2 AS second_number;
END //
DELIMITER ;
