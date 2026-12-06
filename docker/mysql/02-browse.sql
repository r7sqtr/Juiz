SET NAMES utf8mb4;
USE juiz_test;

CREATE TABLE numbers (n INT PRIMARY KEY);
INSERT INTO numbers (n)
SELECT a.n + b.n * 10 + c.n * 100 FROM digits a, digits b, digits c;

CREATE TABLE order_items (
  order_id INT NOT NULL,
  line_no INT NOT NULL,
  sku VARCHAR(20) NOT NULL DEFAULT 'none',
  PRIMARY KEY (order_id, line_no)
) DEFAULT CHARSET = utf8mb4;
INSERT INTO order_items VALUES (1, 1, 'A-1'), (1, 2, 'A-2'), (2, 1, 'B-1');

CREATE TABLE filter_samples (
  id INT PRIMARY KEY,
  label VARCHAR(50)
) DEFAULT CHARSET = utf8mb4;
INSERT INTO filter_samples VALUES
  (1, 'it''s'), (2, 'back\\slash'), (3, '100%'), (4, 'under_score'), (5, 'plain'), (6, NULL);

CREATE TABLE `odd``name` (
  id INT PRIMARY KEY,
  `it's` VARCHAR(10)
) DEFAULT CHARSET = utf8mb4;
INSERT INTO `odd``name` VALUES (1, 'x');

CREATE VIEW v_edit_samples AS SELECT id, label FROM edit_samples WHERE id > 1;

CREATE DEFINER = 'juiz'@'%' FUNCTION add_one(x INT) RETURNS INT DETERMINISTIC NO SQL RETURN x + 1;

CREATE DATABASE juiz_other;
CREATE TABLE juiz_other.other_things (id INT PRIMARY KEY);
GRANT ALL ON juiz_other.* TO 'juiz'@'%';
