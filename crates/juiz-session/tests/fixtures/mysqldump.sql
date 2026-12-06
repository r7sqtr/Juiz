-- MySQL dump 10.13  Distrib 8.4.3, for macos15.1 (arm64)
--
-- Host: 127.0.0.1    Database: shop
-- ------------------------------------------------------
-- Server version	8.4.3

/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
/*!40103 SET TIME_ZONE='+00:00' */;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;

--
-- Table structure for table `itest_fixture_customers`
--

DROP TABLE IF EXISTS `itest_fixture_customers`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `itest_fixture_customers` (
  `id` int NOT NULL AUTO_INCREMENT,
  `name` varchar(100) NOT NULL,
  `note` text,
  `photo` blob,
  `created_at` datetime DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `itest_fixture_customers_name` (`name`)
) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `itest_fixture_customers`
--

LOCK TABLES `itest_fixture_customers` WRITE;
/*!40000 ALTER TABLE `itest_fixture_customers` DISABLE KEYS */;
INSERT INTO `itest_fixture_customers` VALUES (1,'Ann','it\'s \"quoted\" \\path\nnext line',NULL,'2024-01-02 03:04:05'),(2,'Bob;Semi',NULL,NULL,NULL),(3,'日本語🦌','-- not a comment; /* nor this */ # nor this',NULL,'2025-12-31 23:59:59');
/*!40000 ALTER TABLE `itest_fixture_customers` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Table structure for table `itest_fixture_orders`
--

DROP TABLE IF EXISTS `itest_fixture_orders`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `itest_fixture_orders` (
  `id` int NOT NULL,
  `customer_id` int NOT NULL,
  `amount` decimal(10,2) NOT NULL,
  `flags` bit(4) DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `itest_fixture_orders_customer` (`customer_id`),
  CONSTRAINT `itest_fixture_orders_customer` FOREIGN KEY (`customer_id`) REFERENCES `itest_fixture_customers` (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `itest_fixture_orders`
--

LOCK TABLES `itest_fixture_orders` WRITE;
/*!40000 ALTER TABLE `itest_fixture_orders` DISABLE KEYS */;
INSERT INTO `itest_fixture_orders` VALUES (10,1,12.50,_binary '\n'),(11,3,-0.01,NULL),(12,2,99999999.99,_binary '\0');
/*!40000 ALTER TABLE `itest_fixture_orders` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Temporary view structure for view `itest_fixture_names`
--

DROP TABLE IF EXISTS `itest_fixture_names`;
/*!50001 DROP VIEW IF EXISTS `itest_fixture_names`*/;
SET @saved_cs_client     = @@character_set_client;
/*!50503 SET character_set_client = utf8mb4 */;
/*!50001 CREATE VIEW `itest_fixture_names` AS SELECT 
 1 AS `id`,
 1 AS `name`*/;
SET character_set_client = @saved_cs_client;

--
-- Dumping routines for database 'shop'
--
/*!50003 DROP PROCEDURE IF EXISTS `itest_fixture_count` */;
/*!50003 SET @saved_cs_client      = @@character_set_client */ ;
/*!50003 SET @saved_cs_results     = @@character_set_results */ ;
/*!50003 SET @saved_col_connection = @@collation_connection */ ;
/*!50003 SET character_set_client  = utf8mb4 */ ;
/*!50003 SET character_set_results = utf8mb4 */ ;
/*!50003 SET collation_connection  = utf8mb4_unicode_ci */ ;
/*!50003 SET @saved_sql_mode       = @@sql_mode */ ;
/*!50003 SET sql_mode              = 'ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION' */ ;
DELIMITER ;;
CREATE DEFINER=`juiz`@`%` PROCEDURE `itest_fixture_count`(OUT total INT)
BEGIN
  -- count; them all
  SELECT COUNT(*) INTO total FROM itest_fixture_customers WHERE name <> 'x;y';
END ;;
DELIMITER ;
/*!50003 SET sql_mode              = @saved_sql_mode */ ;
/*!50003 SET character_set_client  = @saved_cs_client */ ;
/*!50003 SET character_set_results = @saved_cs_results */ ;
/*!50003 SET collation_connection  = @saved_col_connection */ ;

--
-- Final view structure for view `itest_fixture_names`
--

/*!50001 DROP VIEW IF EXISTS `itest_fixture_names`*/;
/*!50001 SET @saved_cs_client          = @@character_set_client */;
/*!50001 SET @saved_cs_results         = @@character_set_results */;
/*!50001 SET @saved_col_connection     = @@collation_connection */;
/*!50001 SET character_set_client      = utf8mb4 */;
/*!50001 SET character_set_results     = utf8mb4 */;
/*!50001 SET collation_connection      = utf8mb4_unicode_ci */;
/*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`juiz`@`%` SQL SECURITY DEFINER */
/*!50001 VIEW `itest_fixture_names` AS select `itest_fixture_customers`.`id` AS `id`,`itest_fixture_customers`.`name` AS `name` from `itest_fixture_customers` */;
/*!50001 SET character_set_client      = @saved_cs_client */;
/*!50001 SET character_set_results     = @saved_cs_results */;
/*!50001 SET collation_connection      = @saved_col_connection */;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;

/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;

-- Dump completed on 2026-11-20 10:00:00
