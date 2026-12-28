-- Takes a store from version 7 back to 6, for a Floor from before there were several Macs. Close every program that
-- has the store open, make a copy of it first, then:  sqlite3 ~/.floor/floor.db < back-to-6.sql
--
-- Version 7 changed no row that was there, so nothing has to be put back. Every post, agent, name and read mark stays,
-- also those of other Macs. What goes is which Mac an agent was on, and what a lost answer had given out.
BEGIN IMMEDIATE;
DROP VIEW seats;
DROP TABLE macs;
DROP TABLE first_mac;
DROP TABLE topic_macs;
DROP TABLE given;
DROP TABLE unanswered;
PRAGMA user_version=6;
COMMIT;
