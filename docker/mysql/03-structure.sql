SET NAMES utf8mb4;
USE juiz_test;

CREATE TABLE authors (
  id INT AUTO_INCREMENT PRIMARY KEY,
  name VARCHAR(100) NOT NULL,
  updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6)
) DEFAULT CHARSET = utf8mb4;

CREATE TABLE books (
  id INT AUTO_INCREMENT PRIMARY KEY,
  author_id INT NOT NULL,
  title VARCHAR(200) NOT NULL COMMENT 'display title',
  CONSTRAINT books_author_fk FOREIGN KEY (author_id) REFERENCES authors (id) ON DELETE CASCADE,
  UNIQUE KEY books_title_unique (author_id, title),
  KEY books_title_index (title)
) DEFAULT CHARSET = utf8mb4;

CREATE TRIGGER books_trim_title BEFORE INSERT ON books
FOR EACH ROW SET NEW.title = TRIM(NEW.title);

INSERT INTO authors (name) VALUES ('Ann'), ('Ben');
INSERT INTO books (author_id, title) VALUES (1, '  First  '), (2, 'Second');
